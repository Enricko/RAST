// Reusable appearance editor: wallpaper source, fit/position/overlay and theme.
//
// Used by the Personalize dialog and by Control Panel → Appearance, which both
// save every change automatically (see createAppearanceAutoSave). The draft
// is local; only the caller persists it through the shared AppearanceService.
// Changes saved elsewhere (the tray theme toggle, the taskbar menu, another
// session) are taken into the draft as they arrive, so the next automatic
// save never undoes them.

import {
  ACCENT_PRESETS,
  BUILTIN_WALLPAPERS,
  TASKBAR_POSITIONS,
  WALLPAPER_POSITIONS,
  accentPreset,
  appearancePatch,
  applyAppearancePatch,
  hasAppearanceChanges,
  isEmptyAppearancePatch,
  normalizeAppearance,
  resolveTheme,
  uploadUrl,
  type AccentId,
  type Appearance,
  type AppearanceService,
  type TaskbarPosition,
  type ThemeSetting,
  type WallpaperFit,
  type WallpaperPosition,
} from "./appearance";
import { segmented } from "./components";
import { h } from "./dom";
import { formatBytes } from "./format";
import { iconSvg } from "./icons";
import type { AppContext } from "./app";
import type { ToastCenter } from "./toast";
import { confirmDialog, errorMessage } from "./ui";
import { openWallpaperFrameDialog } from "./wallpaper-crop";
import { DEFAULT_FRAMING, isDefaultFraming, positionToCropPercent } from "./wallpaper-crop-math";

export interface AppearanceEditorOptions {
  service: AppearanceService;
  toast: ToastCenter;
  /** Show the light/dark/system theme control (default true). */
  showTheme?: boolean;
  /** Show the ten accent presets (default true). */
  showAccents?: boolean;
  /** Show the taskbar edge (bottom, top, left, right) control (default true). */
  showTaskbar?: boolean;
  /** Called for every draft change (used for live preview). */
  onChange?: (draft: Appearance) => void;
  /**
   * Called immediately before a server mutation owned by this editor (save,
   * reset, upload, delete) so the realtime layer can ignore the echo event.
   */
  onLocalMutation?: () => void;
  /** Max upload size from the server (bytes). */
  maxUploadBytes?: number;
  /** In a window: confirmations stay with it (see AppContext.dialog). */
  dialogs?: Pick<AppContext, "dialog" | "onDialog">;
  /** The file dialog, for a wallpaper of the person's own. */
  chooseFiles: (options: { title: string; confirmLabel: string; accept: string }) => Promise<File[]>;
}

export interface AppearanceEditor {
  el: HTMLElement;
  getDraft(): Appearance;
  setDraft(draft: Appearance): void;
  applyServerAppearance(appearance: Appearance): void;
  /** True when the draft has changes that are not saved yet. */
  isDirty(): boolean;
  /** Revert the draft to the saved appearance (does not call the server). */
  discard(): Appearance;
  /** Save what changed since the last save (keeps edits made meanwhile). */
  save(): Promise<Appearance>;
  reset(): Promise<Appearance>;
  dispose(): void;
}

const COLOR_PRESETS = [
  "#1B2430",
  "#27313D",
  "#3C4754",
  "#4B5560",
  "#5B6B5F",
  "#2E4756",
  "#443C5C",
  "#6B4F3F",
];

export function createAppearanceEditor(options: AppearanceEditorOptions): AppearanceEditor {
  const service = options.service;
  const toast = options.toast;
  const maxBytes = options.maxUploadBytes ?? service.value.limits?.maxBytes ?? 10 * 1024 * 1024;
  // The saved appearance the draft is based on, and the draft itself. Their
  // difference is what the next save sends.
  let baseline = normalizeAppearance(service.value);
  let draft = baseline;
  const disposers: Array<() => void> = [];

  async function askDeleteUpload(uploadId: string): Promise<void> {
    const ok = await confirmDialog({
      title: "Delete wallpaper",
      message: "Delete this uploaded wallpaper? If it is currently active the desktop falls back to the default wallpaper.",
      confirmLabel: "Delete",
      danger: true,
      ...(options.dialogs ? { session: options.dialogs.dialog("wallpaper-delete", { uploadId }) } : {}),
    });
    if (!ok) return;
    options.onLocalMutation?.();
    try {
      const updated = await service.removeUpload(uploadId);
      // Keep the rest of the draft; only a draft that pointed at
      // the deleted image falls back to the saved wallpaper.
      const usedDeleted = draft.wallpaper.kind === "upload" && draft.wallpaper.uploadId === uploadId;
      draft = normalizeAppearance({
        ...draft,
        uploads: updated.uploads,
        wallpaper: usedDeleted ? updated.wallpaper : draft.wallpaper,
      });
      emitChange();
      toast.success("Wallpaper deleted");
    } catch (error) {
      toast.error(errorMessage(error));
    }
  }

  const themeSection = options.showTheme === false ? null : buildThemeSection();
  const accentSection = options.showAccents === false ? null : buildAccentSection();
  const taskbarSection = options.showTaskbar === false ? null : buildTaskbarSection();
  const gallerySection = buildGallerySection();
  const colorSection = buildColorSection();
  const layoutSection = buildLayoutSection();
  const uploadSection = buildUploadSection();

  const el = h(
    "div",
    { class: "appearance-layout" },
    themeSection?.el ?? null,
    accentSection?.el ?? null,
    taskbarSection?.el ?? null,
    gallerySection.el,
    uploadSection.el,
    colorSection.el,
    layoutSection.el,
  );

  function emitChange(): void {
    draft = normalizeAppearance(draft);
    refresh();
    options.onChange?.(draft);
  }

  function setKind(kind: "builtin" | "upload" | "color"): void {
    draft = { ...draft, wallpaper: { ...draft.wallpaper, kind } };
    emitChange();
  }

  function activeWallpaperImage(): { url: string; width?: number; height?: number } | null {
    const wp = draft.wallpaper;
    if (wp.kind === "upload" && wp.uploadId) {
      const item = (draft.uploads ?? []).find((u) => u.id === wp.uploadId);
      return { url: uploadUrl(wp.uploadId), width: item?.width, height: item?.height };
    }
    if (wp.kind === "builtin") {
      const item = BUILTIN_WALLPAPERS.find((b) => b.id === wp.builtinId);
      if (item) return { url: item.file };
    }
    return null;
  }

  async function openFramingEditor(): Promise<void> {
    const active = activeWallpaperImage();
    if (!active) return;
    const before = {
      cropX: draft.wallpaper.cropX,
      cropY: draft.wallpaper.cropY,
      cropZoom: draft.wallpaper.cropZoom,
    };
    const result = await openWallpaperFrameDialog({
      imageUrl: active.url,
      initial: before,
      imageSize: active.width && active.height ? { width: active.width, height: active.height } : undefined,
      overlay: draft.wallpaper.overlay,
      within: el,
      onPreview: (framing) => {
        draft = {
          ...draft,
          wallpaper: {
            ...draft.wallpaper,
            fit: "cover",
            cropX: framing.cropX,
            cropY: framing.cropY,
            cropZoom: framing.cropZoom,
          },
        };
        emitChange();
      },
    });
    if (result.kind === "apply") {
      draft = {
        ...draft,
        wallpaper: {
          ...draft.wallpaper,
          fit: "cover",
          cropX: result.framing.cropX,
          cropY: result.framing.cropY,
          cropZoom: result.framing.cropZoom,
        },
      };
      emitChange();
    } else {
      draft = {
        ...draft,
        wallpaper: {
          ...draft.wallpaper,
          cropX: before.cropX,
          cropY: before.cropY,
          cropZoom: before.cropZoom,
        },
      };
      emitChange();
    }
  }

  function refresh(): void {
    themeSection?.refresh(draft);
    accentSection?.refresh(draft);
    taskbarSection?.refresh(draft);
    gallerySection.refresh(draft);
    uploadSection.refresh(draft);
    colorSection.refresh(draft);
    layoutSection.refresh(draft);
  }

  // ------------------------------------------------------------- theme row
  function buildThemeSection(): { el: HTMLElement; refresh: (draft: Appearance) => void } {
    const control = segmented<ThemeSetting>({
      items: [
        { value: "light", label: "Light", icon: "sun" },
        { value: "dark", label: "Dark", icon: "moon" },
        { value: "system", label: "System", icon: "monitor" },
      ],
      value: draft.theme,
      ariaLabel: "Colour mode",
      onChange: (value) => {
        draft = { ...draft, theme: value };
        emitChange();
      },
    });
    const el = section(
      "Mode",
      "Light, dark, or follow the operating system. The wallpaper and accent stay the same.",
      h("div", { class: "appearance-row" }, control.el),
      h(
        "div",
        { class: "appearance-preview-note" },
        iconSvg("info", 14),
        "System mode resolves in each browser and follows live OS changes.",
      ),
    );
    return {
      el,
      refresh: (state) => control.setValue(state.theme),
    };
  }

  // ------------------------------------------------------------ taskbar edge
  function buildTaskbarSection(): { el: HTMLElement; refresh: (draft: Appearance) => void } {
    const control = segmented<TaskbarPosition>({
      items: TASKBAR_POSITIONS.map((position) => ({ value: position.id, label: position.label })),
      value: draft.taskbarPosition,
      ariaLabel: "Taskbar position",
      onChange: (value) => {
        draft = { ...draft, taskbarPosition: value };
        emitChange();
      },
    });
    const el = section(
      "Taskbar",
      "Put the taskbar on any edge of the screen. Windows, the Start menu and desktop icons make room for it.",
      h("div", { class: "appearance-row" }, control.el),
      h(
        "div",
        { class: "appearance-preview-note" },
        iconSvg("info", 14),
        "Drag taskbar buttons to change their order. You can also right-click the taskbar to move it.",
      ),
    );
    return {
      el,
      refresh: (state) => control.setValue(state.taskbarPosition),
    };
  }

  // ------------------------------------------------------- accent presets (10)
  function buildAccentSection(): { el: HTMLElement; refresh: (draft: Appearance) => void } {
    const grid = h("div", { class: "accent-grid", role: "radiogroup", ariaLabel: "Accent colour" });
    const buttons: HTMLButtonElement[] = [];
    const preview = h("div", { class: "accent-preview", ariaHidden: true });

    function renderPreview(): void {
      const preset = accentPreset(draft.accent);
      const dark = resolveTheme(draft.theme) === "dark";
      const css = dark ? preset.dark : preset.light;
      preview.replaceChildren(
        h("button", { class: "btn btn-primary btn-sm", type: "button", tabIndex: -1 }, "Primary"),
        h("span", { class: "accent-preview-link" }, "A link"),
        h("span", { class: "accent-preview-selection" }, "Selected"),
        h("input", {
          class: "input",
          type: "text",
          value: "Form field",
          tabIndex: -1,
          style: "max-width:140px",
        }),
        h("span", { class: "small faint" }, css.toUpperCase()),
      );
    }

    function selectAccent(id: AccentId, focus = false): void {
      draft = { ...draft, accent: id };
      for (const button of buttons) {
        const active = button.dataset.accent === id;
        button.classList.toggle("is-selected", active);
        button.setAttribute("aria-checked", String(active));
        button.tabIndex = active ? 0 : -1;
      }
      renderPreview();
      emitChange();
      if (focus) buttons.find((b) => b.dataset.accent === id)?.focus();
    }

    ACCENT_PRESETS.forEach((preset, index) => {
      const swatch = h("span", {
        class: "accent-swatch",
        style: `--swatch:${preset.light}`,
        dataset: { light: preset.light, dark: preset.dark },
      });
      const button = h(
        "button",
        {
          class: "accent-option",
          type: "button",
          role: "radio",
          ariaChecked: false,
          dataset: { accent: preset.id },
          onClick: () => selectAccent(preset.id),
          onKeyDown: (event) => {
            const keys = ["ArrowRight", "ArrowDown", "ArrowLeft", "ArrowUp", "Home", "End"];
            if (!keys.includes(event.key)) return;
            event.preventDefault();
            let next = index;
            if (event.key === "ArrowRight" || event.key === "ArrowDown") next = (index + 1) % buttons.length;
            else if (event.key === "ArrowLeft" || event.key === "ArrowUp") next = (index - 1 + buttons.length) % buttons.length;
            else if (event.key === "Home") next = 0;
            else if (event.key === "End") next = buttons.length - 1;
            const target = buttons[next];
            if (target?.dataset.accent) selectAccent(target.dataset.accent as AccentId, true);
          },
        },
        swatch,
        h(
          "span",
          { class: "accent-name" },
          h("span", { class: "accent-label" }, preset.label),
          h("span", { class: "accent-hex" }, preset.light.toUpperCase()),
        ),
      );
      buttons.push(button);
      grid.appendChild(button);
    });

    const el = section(
      "Colors",
      "Ten presets. Success, warning and error keep their own semantic colours.",
      grid,
      preview,
    );
    return {
      el,
      refresh: (state) => {
        const dark = resolveTheme(state.theme) === "dark";
        for (const button of buttons) {
          const id = button.dataset.accent as AccentId;
          const preset = accentPreset(id);
          const active = state.accent === id;
          button.classList.toggle("is-selected", active);
          button.setAttribute("aria-checked", String(active));
          button.tabIndex = active ? 0 : -1;
          const swatch = button.querySelector<HTMLElement>(".accent-swatch");
          const hex = button.querySelector<HTMLElement>(".accent-hex");
          if (swatch) swatch.style.setProperty("--swatch", dark ? preset.dark : preset.light);
          if (hex) hex.textContent = (dark ? preset.dark : preset.light).toUpperCase();
        }
        renderPreview();
      },
    };
  }

  // --------------------------------------------------- built-in wallpapers
  function buildGallerySection(): { el: HTMLElement; refresh: (draft: Appearance) => void } {
    const gallery = h("div", { class: "wallpaper-gallery" });
    const tiles = new Map<string, HTMLButtonElement>();
    for (const wallpaper of BUILTIN_WALLPAPERS) {
      const tile = h(
        "button",
        {
          class: "wallpaper-tile",
          type: "button",
          ariaPressed: false,
          onClick: () => {
            draft = {
              ...draft,
              wallpaper: {
                ...draft.wallpaper,
                kind: "builtin",
                builtinId: wallpaper.id,
                ...DEFAULT_FRAMING,
              },
            };
            emitChange();
          },
        },
        h("span", {
          class: "wallpaper-tile-media",
          style: `background-image:url("${wallpaper.file}")`,
        }),
        h("span", { class: "wallpaper-tile-label" }, wallpaper.label),
        h("span", { class: "wallpaper-tile-detail" }, wallpaper.detail),
      );
      tiles.set(wallpaper.id, tile);
      gallery.appendChild(tile);
    }
    const colorTile = h(
      "button",
      {
        class: "wallpaper-tile",
        type: "button",
        ariaPressed: false,
        onClick: () => setKind("color"),
      },
      h("span", { class: "wallpaper-tile-media", style: "background:var(--surface-3)" }, h("span", { class: "color-tile-dot" })),
      h("span", { class: "wallpaper-tile-label" }, "Solid colour"),
      h("span", { class: "wallpaper-tile-detail" }, "A calm single colour, no image"),
    );
    colorTile.querySelector(".wallpaper-tile-media")?.appendChild(
      h("span", { class: "color-tile-preview", style: "background:var(--wallpaper-color)" }),
    );
    gallery.appendChild(colorTile);

    const el = section(
      "Wallpaper",
      "Bundled nature scenes are stored with the application and need no upload.",
      gallery,
    );
    return {
      el,
      refresh: (state) => {
        const selectedBuiltin = state.wallpaper.kind === "builtin" ? state.wallpaper.builtinId : "";
        for (const [id, tile] of tiles) {
          const active = id === selectedBuiltin;
          tile.classList.toggle("is-selected", active);
          tile.setAttribute("aria-pressed", String(active));
        }
        const colorActive = state.wallpaper.kind === "color";
        colorTile.classList.toggle("is-selected", colorActive);
        colorTile.setAttribute("aria-pressed", String(colorActive));
        const preview = colorTile.querySelector<HTMLElement>(".color-tile-preview");
        if (preview) preview.style.background = state.wallpaper.color;
      },
    };
  }

  // ----------------------------------------------------------- solid colour
  function buildColorSection(): { el: HTMLElement; refresh: (draft: Appearance) => void } {
    const input = h("input", {
      class: "color-input",
      type: "color",
      value: draft.wallpaper.color,
      ariaLabel: "Wallpaper colour",
    });
    input.addEventListener("input", () => {
      draft = { ...draft, wallpaper: { ...draft.wallpaper, kind: "color", color: input.value } };
      emitChange();
    });
    const swatches = h("div", { class: "color-swatches" });
    const swatchButtons: HTMLButtonElement[] = [];
    for (const color of COLOR_PRESETS) {
      const swatch = h("button", {
        class: "color-swatch",
        type: "button",
        title: color,
        ariaLabel: `Use colour ${color}`,
        style: `background:${color}`,
        onClick: () => {
          draft = { ...draft, wallpaper: { ...draft.wallpaper, kind: "color", color } };
          input.value = color;
          emitChange();
        },
      });
      swatchButtons.push(swatch);
      swatches.appendChild(swatch);
    }
    const el = section(
      "Solid colour",
      "Useful on low-power displays or for a distraction-free desktop.",
      h("div", { class: "color-row" }, input, swatches),
    );
    return {
      el,
      refresh: (state) => {
        if (state.wallpaper.kind === "color") input.value = state.wallpaper.color;
        for (const swatch of swatchButtons) {
          swatch.classList.toggle("is-selected", swatch.title === state.wallpaper.color);
        }
      },
    };
  }

  // ------------------------------------------------------ uploads (private)
  function buildUploadSection(): { el: HTMLElement; refresh: (draft: Appearance) => void } {
    const list = h("div", { class: "wallpaper-upload-row" });
    const empty = h("div", { class: "wallpaper-upload-empty" }, "No private wallpapers yet.");
    const choose = h(
      "button",
      { class: "btn btn-sm", type: "button" },
      iconSvg("upload", 15),
      "Choose image…",
    );
    const status = h("span", { class: "field-hint" }, `JPEG, PNG or WebP · up to ${formatBytes(maxBytes)}`);
    choose.addEventListener("click", () => {
      void options
        .chooseFiles({ title: "Choose a wallpaper", confirmLabel: "Choose", accept: "image/jpeg,image/png,image/webp" })
        .then((files) => (files[0] ? handleUpload(files[0]) : undefined))
        .catch((error: unknown) => toast.error(errorMessage(error)));
    });
    const zone = h(
      "div",
      { class: "wallpaper-upload-zone" },
      choose,
      status,
    );

    async function handleUpload(file: File): Promise<void> {
      const hintText = `JPEG, PNG or WebP · up to ${formatBytes(maxBytes)}`;
      if (file.size > maxBytes) {
        toast.error(`Image is too large (${formatBytes(file.size)}). Maximum is ${formatBytes(maxBytes)}.`);
        return;
      }
      choose.disabled = true;
      status.textContent = "Uploading and validating…";
      options.onLocalMutation?.();
      try {
        const upload = await service.upload(file);
        // Keep the uploaded image untouched; display framing can be adjusted
        // non-destructively at any time without re-uploading.
        draft = {
          ...draft,
          uploads: service.value.uploads,
          wallpaper: {
            ...draft.wallpaper,
            kind: "upload",
            uploadId: upload.id,
            fit: "cover",
            ...DEFAULT_FRAMING,
          },
        };
        emitChange();
        status.textContent = hintText;
        toast.success("Wallpaper uploaded");
        void openFramingEditor();
      } catch (error) {
        toast.error(errorMessage(error));
        status.textContent = hintText;
      } finally {
        choose.disabled = false;
      }
    }

    const el = section(
      "My wallpapers",
      "Private to your account. Other users cannot open these images.",
      empty,
      list,
      zone,
    );
    let lastUploads: string[] = [];
    return {
      el,
      refresh: (state) => {
        const uploads = state.uploads ?? [];
        const signature = uploads.map((upload) => upload.id).join(",");
        empty.hidden = uploads.length > 0;
        if (signature === lastUploads.join(",")) {
          for (const card of Array.from(list.children)) {
            const id = (card as HTMLElement).dataset.uploadId;
            card.classList.toggle(
              "is-selected",
              state.wallpaper.kind === "upload" && state.wallpaper.uploadId === id,
            );
          }
          return;
        }
        lastUploads = uploads.map((upload) => upload.id);
        list.replaceChildren();
        for (const upload of uploads) {
          const media = h("span", {
            class: "wallpaper-tile-media",
            style: `background-image:url("${uploadUrl(upload.id)}")`,
          });
          if (state.wallpaper.kind === "upload" && state.wallpaper.uploadId === upload.id) {
            media.appendChild(h("span", { class: "wallpaper-tile-check" }, "✓"));
          }
          const remove = h(
            "button",
            {
              class: "btn btn-sm btn-subtle",
              type: "button",
              title: "Delete this wallpaper",
              ariaLabel: "Delete this wallpaper",
              onClick: () => void askDeleteUpload(upload.id),
            },
            iconSvg("trash", 14),
          );
          const select = h(
            "button",
            {
              class: "wallpaper-tile",
              type: "button",
              style: "flex:1;min-width:0",
              onClick: () => {
                draft = {
                  ...draft,
                  wallpaper: { ...draft.wallpaper, kind: "upload", uploadId: upload.id },
                };
                emitChange();
              },
            },
            media,
            h(
              "span",
              { class: "wallpaper-upload-actions" },
              h("span", { class: "wallpaper-upload-name" }, `${upload.width}×${upload.height}`),
              h("span", { class: "wallpaper-upload-name" }, formatBytes(upload.sizeBytes)),
            ),
          );
          const adjust = h(
            "button",
            {
              class: "btn btn-sm btn-subtle",
              type: "button",
              title: "Adjust display framing & zoom",
              ariaLabel: "Adjust display framing",
              onClick: () => {
                const switching = draft.wallpaper.kind !== "upload" || draft.wallpaper.uploadId !== upload.id;
                draft = {
                  ...draft,
                  wallpaper: {
                    ...draft.wallpaper,
                    kind: "upload",
                    uploadId: upload.id,
                    ...(switching ? DEFAULT_FRAMING : {}),
                  },
                };
                emitChange();
                void openFramingEditor();
              },
            },
            iconSvg("maximize", 14),
          );
          const card = h(
            "div",
            { class: "wallpaper-upload-card", dataset: { uploadId: upload.id } },
            select,
            h(
              "div",
              { class: "wallpaper-upload-actions" },
              h("span", { class: "wallpaper-upload-name" }, "Private"),
              h("div", { class: "wallpaper-upload-btns" }, adjust, remove),
            ),
          );
          if (state.wallpaper.kind === "upload" && state.wallpaper.uploadId === upload.id) {
            card.classList.add("is-selected");
          }
          list.appendChild(card);
        }
      },
    };
  }

  // ----------------------------------------------------- fit / position / overlay
  function buildLayoutSection(): { el: HTMLElement; refresh: (draft: Appearance) => void } {
    const fitControl = segmented<WallpaperFit>({
      items: [
        { value: "cover", label: "Cover" },
        { value: "contain", label: "Contain" },
        { value: "center", label: "Center" },
      ],
      value: draft.wallpaper.fit,
      ariaLabel: "Image fit",
      onChange: (fit) => {
        draft = { ...draft, wallpaper: { ...draft.wallpaper, fit } };
        emitChange();
      },
    });
    const fitGroup = fitControl.el;

    const positionGrid = h("div", { class: "position-grid", role: "group", ariaLabel: "Image position" });
    const positionButtons = new Map<WallpaperPosition, HTMLButtonElement>();
    for (const position of WALLPAPER_POSITIONS) {
      const button = h("button", {
        class: "position-cell",
        type: "button",
        title: position.label,
        ariaLabel: `Position ${position.label}`,
        ariaPressed: false,
        onClick: () => {
          const coords = positionToCropPercent(position.id);
          draft = {
            ...draft,
            wallpaper: {
              ...draft.wallpaper,
              position: position.id,
              cropX: coords.cropX,
              cropY: coords.cropY,
            },
          };
          emitChange();
        },
      });
      positionButtons.set(position.id, button);
      positionGrid.appendChild(button);
    }

    const overlayInput = h("input", {
      type: "range",
      min: "0",
      max: "60",
      step: "5",
      value: String(draft.wallpaper.overlay),
      ariaLabel: "Dark overlay",
    });
    const overlayValue = h("span", { class: "appearance-range-value" }, `${draft.wallpaper.overlay}%`);
    overlayInput.addEventListener("input", () => {
      const overlay = Number(overlayInput.value);
      overlayValue.textContent = `${overlay}%`;
      draft = { ...draft, wallpaper: { ...draft.wallpaper, overlay } };
      emitChange();
    });

    const framingBtn = h(
      "button",
      {
        class: "btn btn-sm",
        type: "button",
        onClick: () => void openFramingEditor(),
      },
      iconSvg("maximize", 14),
      "Adjust framing…",
    );
    const framingResetBtn = h(
      "button",
      {
        class: "btn btn-sm btn-subtle",
        type: "button",
        hidden: true,
        onClick: () => {
          draft = {
            ...draft,
            wallpaper: { ...draft.wallpaper, position: "center", ...DEFAULT_FRAMING },
          };
          emitChange();
        },
      },
      "Reset",
    );
    const framingSummary = h("span", { class: "field-hint" }, "Default (100%)");
    const framingField = h(
      "div",
      { class: "appearance-field" },
      h("span", { class: "appearance-field-label" }, "Display crop"),
      h("div", { class: "wallpaper-framing-row" }, framingBtn, framingResetBtn, framingSummary),
    );

    const el = section(
      "Layout",
      "Control how the image fills the desktop, adjust display framing without re-uploading, and darken for legibility.",
      h(
        "div",
        { class: "appearance-row", style: "margin-bottom:12px" },
        h("div", { class: "appearance-field" }, h("span", { class: "appearance-field-label" }, "Fit"), fitGroup),
        h(
          "div",
          { class: "appearance-field" },
          h("span", { class: "appearance-field-label" }, "Position"),
          positionGrid,
        ),
        framingField,
        h(
          "div",
          { class: "appearance-field", style: "flex:1;min-width:220px" },
          h("span", { class: "appearance-field-label" }, "Dark overlay"),
          h("div", { class: "appearance-range" }, overlayInput, overlayValue),
        ),
      ),
      h("div", { class: "appearance-preview-note" }, iconSvg("info", 14), "Display crop adjusts focal point and zoom non-destructively so you can re-frame any time without re-uploading."),
    );
    return {
      el,
      refresh: (state) => {
        fitControl.setValue(state.wallpaper.fit);
        for (const [position, button] of positionButtons) {
          const active = state.wallpaper.position === position;
          button.classList.toggle("is-selected", active);
          button.setAttribute("aria-pressed", String(active));
        }
        overlayInput.value = String(state.wallpaper.overlay);
        overlayValue.textContent = `${state.wallpaper.overlay}%`;
        const hasImage = state.wallpaper.kind !== "color";
        framingBtn.disabled = !hasImage;
        const custom = !isDefaultFraming({
          cropX: state.wallpaper.cropX,
          cropY: state.wallpaper.cropY,
          cropZoom: state.wallpaper.cropZoom,
        });
        framingResetBtn.hidden = !hasImage || !custom;
        framingSummary.textContent = !hasImage
          ? "Solid colour"
          : custom
            ? `${Math.round(state.wallpaper.cropZoom * 100)}% · ${Math.round(state.wallpaper.cropX)}%, ${Math.round(state.wallpaper.cropY)}%`
            : "Default (100%)";
      },
    };
  }

  refresh();

  // Follow the saved appearance: whatever was saved (here or elsewhere) becomes
  // the new baseline, and edits not saved yet stay on top of it.
  disposers.push(
    service.subscribe((value) => {
      const next = normalizeAppearance(value);
      const pending = appearancePatch(baseline, normalizeAppearance(draft));
      baseline = next;
      const rebased = applyAppearancePatch(next, pending);
      const changed = JSON.stringify(rebased) !== JSON.stringify(normalizeAppearance(draft));
      draft = rebased;
      if (changed) emitChange();
    }),
  );

  // "Delete wallpaper" opens again in a window (a reload, another device)
  // while the wallpaper is still there.
  if (options.dialogs) {
    disposers.push(
      options.dialogs.onDialog("wallpaper-delete", (params) => {
        const uploadId = ((params ?? {}) as { uploadId?: unknown }).uploadId;
        if (typeof uploadId === "string" && (draft.uploads ?? []).some((upload) => upload.id === uploadId)) {
          void askDeleteUpload(uploadId);
        }
      }),
    );
  }

  return {
    el,
    getDraft: () => normalizeAppearance(draft),
    setDraft: (next) => {
      draft = normalizeAppearance(next);
      refresh();
    },
    applyServerAppearance: (appearance) => {
      baseline = normalizeAppearance(appearance);
      draft = baseline;
      refresh();
    },
    isDirty: () => hasAppearanceChanges(baseline, draft),
    discard: () => {
      draft = baseline;
      refresh();
      return draft;
    },
    save: async () => {
      // Only what the user changed: settings this tab did not touch keep
      // whatever the server has (another device may have saved meanwhile).
      // The draft is not replaced by the response: the subscription above
      // moves the baseline, and edits made while this save ran stay.
      const patch = appearancePatch(baseline, normalizeAppearance(draft));
      if (isEmptyAppearancePatch(patch)) return baseline;
      options.onLocalMutation?.();
      return service.save(patch);
    },
    reset: async () => {
      // The server keeps the persisted theme and accent on reset; its
      // response replaces the draft, unsaved edits included.
      options.onLocalMutation?.();
      const reset = await service.reset();
      baseline = normalizeAppearance(reset);
      draft = baseline;
      refresh();
      return draft;
    },
    dispose: () => {
      for (const dispose of disposers) dispose();
    },
  };

  function section(title: string, hint: string, ...children: Array<Node | null>): HTMLElement {
    return h(
      "div",
      { class: "appearance-section" },
      h(
        "div",
        { class: "appearance-section-head" },
        h("span", { class: "appearance-section-title" }, title),
        h("span", { class: "appearance-section-hint" }, hint),
      ),
      ...children.filter((child): child is Node => child !== null),
    );
  }
}

/** Validate a draft that is about to be saved (mirrors the API contract). */
export function validateAppearanceDraft(appearance: Appearance): string | null {
  const wallpaper = appearance.wallpaper;
  if (wallpaper.kind === "upload") {
    if (!wallpaper.uploadId) return "Choose one of your uploaded wallpapers or switch back to a built-in one.";
    const upload = appearance.uploads.find((item) => item.id === wallpaper.uploadId);
    if (!upload) return "That uploaded wallpaper is no longer available. Pick another one.";
  }
  if (wallpaper.kind === "color" && !/^#[0-9a-fA-F]{6}$/.test(wallpaper.color)) {
    return "Pick a solid colour in the format #RRGGBB.";
  }
  if (wallpaper.kind === "builtin" && !BUILTIN_WALLPAPERS.some((item) => item.id === wallpaper.builtinId)) {
    return "That built-in wallpaper is not available in this build.";
  }
  if (!Number.isFinite(wallpaper.overlay) || wallpaper.overlay < 0 || wallpaper.overlay > 60) {
    return "The dark overlay must be between 0% and 60%.";
  }
  return null;
}

// ---------------------------------------------------------------------------
// Automatic saving
//
// Both surfaces (Control Panel → Appearance and the Personalize dialog) save
// every change on their own: there is no Save button. A change waits a moment
// (so dragging the overlay slider or clicking through accents is one save),
// saves run one at a time, and a change made while a save runs is saved right
// after it. The status line says what is happening:
//
//   saved   -> "All changes saved"
//   pending -> "Saving…" (waiting for the user to pause)
//   saving  -> "Saving…"
//   invalid -> the validation message; nothing is sent until it is fixed
//   error   -> "Could not save" with the reason and a "Try again" button
//
// Closing the page or the dialog saves what is still waiting instead of
// throwing it away.
// ---------------------------------------------------------------------------

export type AppearanceAutoSaveState = "saved" | "pending" | "saving" | "invalid" | "error";

export interface AppearanceAutoSaveOptions {
  /** True while the draft has changes that are not saved yet. */
  isDirty: () => boolean;
  /** A message when the draft cannot be saved as it is, otherwise null. */
  validate: () => string | null;
  /** Save the draft; resolves with the saved appearance. */
  save: () => Promise<Appearance>;
  /**
   * Show the saved appearance as the draft (used when a save succeeded but
   * the server kept something other than what was sent).
   */
  showSaved?: () => void;
  /** After a save, with `idle` true when nothing is left to save. */
  onSaved?: (saved: Appearance, idle: boolean) => void;
  /** A save that failed after the surface was closed. */
  onBackgroundError?: (error: unknown) => void;
  onStateChange?: (state: AppearanceAutoSaveState) => void;
  /** Controls at the start of the bar (Reset…). */
  leading?: Node[];
  /** Controls at the end of the bar (Done…). */
  trailing?: Node[];
  /** Pause after the last change before saving (ms, default 400). */
  delayMs?: number;
}

export interface AppearanceAutoSave {
  el: HTMLElement;
  status: HTMLElement;
  readonly state: AppearanceAutoSaveState;
  /** True while a change is waiting, being saved, or failed to save. */
  hasUnsaved(): boolean;
  /** Call after every draft change. */
  schedule(): void;
  /** Save what is waiting now; resolves when nothing is in flight. */
  flush(): Promise<void>;
  /** Drop a waiting save (before a reset replaces the draft). */
  cancel(): void;
  /** Stop showing state; a waiting change is still saved. */
  dispose(): void;
}

const DEFAULT_AUTOSAVE_DELAY_MS = 400;

export function createAppearanceAutoSave(options: AppearanceAutoSaveOptions): AppearanceAutoSave {
  const delay = options.delayMs ?? DEFAULT_AUTOSAVE_DELAY_MS;
  let state: AppearanceAutoSaveState = "saved";
  let timer: number | undefined;
  let inFlight: Promise<void> | null = null;
  let editedDuringSave = false;
  let disposed = false;
  let lastError = "";
  let validation: string | null = null;

  const status = h("div", { class: "form-status", role: "status", ariaLive: "polite" });
  const retryButton = h(
    "button",
    { class: "btn btn-sm", type: "button", hidden: true, onClick: () => void run() },
    iconSvg("refresh", 14),
    "Try again",
  );
  const error = h("div", { class: "banner banner-error", hidden: true, role: "alert" });
  const actions = h(
    "div",
    { class: "appearance-actions" },
    ...(options.leading ?? []),
    h("div", { class: "spacer" }),
    status,
    retryButton,
    ...(options.trailing ?? []),
  );
  const el = h("div", { class: "appearance-save appearance-autosave" }, error, actions);

  function setState(next: AppearanceAutoSaveState): void {
    state = next;
    if (disposed) return;
    status.className = "form-status";
    error.hidden = true;
    error.textContent = "";
    retryButton.hidden = true;
    switch (state) {
      case "saved":
        status.replaceChildren(iconSvg("check", 14), document.createTextNode("All changes saved"));
        status.classList.add("is-saved");
        break;
      case "pending":
      case "saving":
        status.replaceChildren(document.createTextNode("Saving…"));
        status.classList.add("is-saving");
        break;
      case "invalid":
        status.replaceChildren(document.createTextNode("Not saved yet"));
        status.classList.add("is-error");
        if (validation) {
          error.hidden = false;
          error.textContent = validation;
        }
        break;
      case "error":
        status.replaceChildren(document.createTextNode("Could not save"));
        status.classList.add("is-error");
        retryButton.hidden = false;
        if (lastError) {
          error.hidden = false;
          error.textContent = lastError;
        }
        break;
    }
    options.onStateChange?.(state);
  }

  function clearTimer(): void {
    if (timer !== undefined) window.clearTimeout(timer);
    timer = undefined;
  }

  function schedule(): void {
    if (inFlight) editedDuringSave = true;
    clearTimer();
    validation = options.validate();
    if (validation) {
      if (!inFlight) setState("invalid");
      return;
    }
    if (!options.isDirty()) {
      if (!inFlight) setState("saved");
      return;
    }
    if (!inFlight) setState("pending");
    timer = window.setTimeout(() => {
      timer = undefined;
      void run();
    }, delay);
  }

  function run(): Promise<void> {
    clearTimer();
    if (inFlight) {
      editedDuringSave = true;
      return inFlight;
    }
    validation = options.validate();
    if (validation) {
      setState("invalid");
      return Promise.resolve();
    }
    if (!options.isDirty()) {
      setState("saved");
      return Promise.resolve();
    }
    editedDuringSave = false;
    setState("saving");
    const attempt = (async () => {
      try {
        const saved = await options.save();
        inFlight = null;
        if (editedDuringSave && options.isDirty()) {
          options.onSaved?.(saved, false);
          await run();
          return;
        }
        // Nothing new since this save started: if the draft still differs,
        // the server kept something else. Show what it saved.
        if (options.isDirty()) options.showSaved?.();
        options.onSaved?.(saved, true);
        setState("saved");
      } catch (saveError) {
        inFlight = null;
        lastError = errorMessage(saveError);
        if (disposed) options.onBackgroundError?.(saveError);
        setState("error");
      }
    })();
    inFlight = attempt;
    return attempt;
  }

  setState("saved");

  return {
    el,
    status,
    get state() {
      return state;
    },
    hasUnsaved: () => state === "pending" || state === "saving" || state === "error" || inFlight !== null || timer !== undefined,
    schedule,
    flush: () => {
      if (timer !== undefined || (!inFlight && options.isDirty())) return run();
      return inFlight ?? Promise.resolve();
    },
    cancel: () => {
      clearTimer();
      if (!inFlight) setState(options.isDirty() ? "pending" : "saved");
    },
    dispose: () => {
      const waiting = timer !== undefined;
      disposed = true;
      if (waiting) void run();
      else clearTimer();
    },
  };
}
