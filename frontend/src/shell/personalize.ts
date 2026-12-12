// "Personalize" dialog: theme, accent, taskbar edge and wallpaper, saved
// automatically like Control Panel → Appearance.
//
// Every change shows on the live desktop at once and is saved to the account a
// moment later, so there is no Apply or Cancel: Done (or Esc / the close
// button) closes the dialog and saves whatever is still waiting.

import {
  applyAppearance,
  beginAppearancePreview,
  endAppearancePreview,
  getAppearanceService,
  getAppearanceSync,
  normalizeAppearance,
  resolveTheme,
  type Appearance,
  type ThemeSetting,
} from "../core/appearance";
import type { ApiClient } from "../core/api";
import { h } from "../core/dom";
import { iconSvg } from "../core/icons";
import type { EventStream } from "../core/sse";
import type { ToastCenter } from "../core/toast";
import { confirmDialog, errorMessage, modal } from "../core/ui";
import {
  createAppearanceAutoSave,
  createAppearanceEditor,
  validateAppearanceDraft,
  type AppearanceEditorOptions,
} from "../core/appearance-editor";

export interface PersonalizeOptions {
  api: ApiClient;
  events: EventStream;
  /** Signed-in account; appearance is cached per user. */
  userId: number;
  toast: ToastCenter;
  chooseFiles: AppearanceEditorOptions["chooseFiles"];
  /** Re-apply the saved theme choice to the store (after a change that was not saved). */
  restoreTheme: () => void;
  /** After a save, once nothing is left to save. */
  onApplied: (appearance: Appearance) => void;
}

function setRootTheme(theme: ThemeSetting): void {
  const resolved = resolveTheme(theme);
  document.documentElement.dataset.theme = resolved;
  document.documentElement.style.colorScheme = resolved;
}

export function openPersonalizeDialog(options: PersonalizeOptions): void {
  const service = getAppearanceService(options.api);
  const sync = getAppearanceSync(options.api, options.events);
  let settled = false;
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
  const showSaved = (): void => {
    exitPreview();
    const saved = normalizeAppearance(service.value);
    applyAppearance(saved);
    setRootTheme(saved.theme);
    options.restoreTheme();
  };

  // Start from the saved look so the preview is WYSIWYG from the first click.
  showSaved();

  const resetButton = h(
    "button",
    { class: "btn", type: "button" },
    iconSvg("wallpaper", 15),
    "Reset to default",
  );
  const doneButton = h("button", { class: "btn btn-primary", type: "button" }, "Done");

  let autosave: ReturnType<typeof createAppearanceAutoSave> | null = null;
  const isSaving = (): boolean => autosave?.state === "saving";

  const editor = createAppearanceEditor({
    service,
    toast: options.toast,
    showTheme: true,
    showAccents: true,
    onLocalMutation: () => sync.markLocalSave(),
    chooseFiles: options.chooseFiles,
    maxUploadBytes: service.value.limits?.maxBytes,
    onChange: (draft) => {
      if (editor.isDirty()) enterPreview();
      applyAppearance(draft, { preview: true });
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
    onSaved: (saved, idle) => {
      sync.markLocalSave();
      if (!idle || editor.isDirty()) return;
      exitPreview();
      setRootTheme(saved.theme);
      options.onApplied(saved);
    },
    onBackgroundError: (error) => {
      showSaved();
      options.toast.error(`Your last appearance change was not saved: ${errorMessage(error)}`);
    },
    onStateChange: (state) => {
      resetButton.disabled = state === "saving";
    },
    leading: [h("div", { class: "appearance-actions-leading" }, resetButton)],
    trailing: [doneButton],
  });
  autosave.el.classList.add("appearance-save-bar");

  resetButton.addEventListener("click", () => {
    void (async () => {
      const ok = await confirmDialog({
        title: "Reset appearance",
        message: "Restore the default wallpaper, fit, position and overlay? Your theme, accent and taskbar position are kept.",
        confirmLabel: "Reset wallpaper",
      });
      if (!ok || isSaving() || settled) return;
      resetButton.disabled = true;
      autosave?.cancel();
      try {
        const reset = await editor.reset();
        sync.markLocalSave();
        exitPreview();
        applyAppearance(reset);
        setRootTheme(reset.theme);
        options.restoreTheme();
        autosave?.schedule();
        options.toast.success("Wallpaper reset to default");
      } catch (error) {
        options.toast.error(errorMessage(error));
        autosave?.schedule();
      } finally {
        resetButton.disabled = isSaving();
      }
    })();
  });

  // Another session saved while a change here was still waiting: take theirs
  // as the base (the waiting change stays on top) and let the save go ahead.
  const unsubscribeConflict = sync.onConflict((external) => {
    service.adopt(external);
    autosave?.schedule();
  });
  const unsubscribeAdopt = sync.onAdopt(() => {
    if (!settled && !editor.isDirty()) showSaved();
  });
  const unsubscribeDirty = sync.registerDirtySource(() => editor.isDirty());

  const closeDialog = (): void => {
    if (settled) return;
    settled = true;
    unsubscribeConflict();
    unsubscribeAdopt();
    unsubscribeDirty();
    const waiting = autosave?.hasUnsaved() && autosave.state !== "error" && autosave.state !== "invalid";
    // A change that is still waiting is saved, not thrown away; the desktop
    // shows it once the save lands (or the saved look if it fails).
    autosave?.dispose();
    editor.dispose();
    if (waiting) exitPreview();
    else showSaved();
    close();
  };

  const body = h(
    "div",
    { class: "personalize-dialog-body" },
    h(
      "p",
      { class: "small muted" },
      "Changes show on the live desktop, including open windows, and are saved to your account automatically.",
    ),
    editor.el,
    autosave.el,
  );

  const close = modal({
    title: "Personalize",
    wide: true,
    body,
    onClose: () => closeDialog(),
  });

  doneButton.addEventListener("click", () => closeDialog());
}
