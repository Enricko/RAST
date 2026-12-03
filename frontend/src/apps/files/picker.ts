// Pickers over the person's files: a folder (File Station's copy and move,
// where a web page window saves) and files (what a web page window's app
// opens with its own Open).

import type { AppContext } from "../../core/app";
import { switchControl } from "../../core/components";
import { clear, h } from "../../core/dom";
import { formatBytes } from "../../core/format";
import type { FileEntry, FileListing } from "../../core/types";
import { errorMessage, modal } from "../../core/ui";
import { fileIcon, iconSvg } from "../../core/icons";
import { isAbortError, type AppLifecycle } from "../../components/lifecycle";
import { isUnavailableError, unavailableReason, unavailableState } from "../../components/states";

export interface FolderPickerOptions {
  title: string;
  confirmLabel: string;
  startPath: string;
  /** Paths being copied/moved: cannot be used as the destination. */
  exclude?: Set<string>;
}

/** Resolves with the chosen destination directory, or null when cancelled. */
export function pickDestination(
  ctx: AppContext,
  lifecycle: AppLifecycle,
  options: FolderPickerOptions,
): Promise<string | null> {
  return new Promise((resolve) => {
    let chosen: string | null = null;
    let currentPath = options.startPath;
    let loading = false;
    let controller = lifecycle.trackController(new AbortController());
    let closed = false;

    const crumbs = h("div", { class: "picker-crumbs" });
    const list = h("div", { class: "picker-list", role: "listbox", ariaLabel: "Folders" });
    const status = h("div", { class: "picker-status small muted" });
    const error = h("div", { class: "form-error", role: "alert" });
    const body = h("div", { class: "col picker-body" }, crumbs, list, status, error);

    const isExcluded = (path: string): boolean => {
      if (!options.exclude) return false;
      for (const excluded of options.exclude) {
        if (path === excluded || path.startsWith(`${excluded}/`)) return true;
      }
      return false;
    };

    const navigate = (path: string): void => {
      currentPath = path;
      error.textContent = "";
      void load(path);
    };

    const load = async (path: string): Promise<void> => {
      controller.abort();
      controller = lifecycle.trackController(new AbortController());
      const request = controller;
      loading = true;
      clear(list);
      clear(crumbs);
      status.textContent = "Loading folders…";
      const parent = path === "/" ? null : path.slice(0, path.lastIndexOf("/")) || "/";
      const crumbRoot = h("button", { class: "picker-crumb", type: "button" }, "Home");
      crumbRoot.addEventListener("click", () => navigate("/"));
      crumbs.appendChild(crumbRoot);
      if (path !== "/") {
        const parts = path.split("/").filter(Boolean);
        let accumulated = "";
        for (const part of parts) {
          accumulated += `/${part}`;
          const target = accumulated;
          const crumb = h("button", { class: "picker-crumb", type: "button" }, part);
          crumb.addEventListener("click", () => navigate(target));
          crumbs.appendChild(h("span", { class: "picker-crumb-sep" }, "/"));
          crumbs.appendChild(crumb);
        }
      }
      try {
        const listing = await ctx.api.get<FileListing>(
          "/api/files",
          { path, page: 1, perPage: 200, sort: "name", order: "asc" },
          { signal: request.signal },
        );
        if (closed) return;
        loading = false;
        clear(list);
        if (parent && !isExcluded(parent)) {
          list.appendChild(folderRow("..", parent, "Parent folder"));
        }
        const dirs = (Array.isArray(listing?.items) ? listing.items : []).filter(
          (entry: FileEntry) => entry.kind === "dir",
        );
        for (const dir of dirs) {
          if (isExcluded(dir.path)) continue;
          list.appendChild(folderRow(dir.name, dir.path, dir.path));
        }
        if (list.children.length === 0) {
          list.appendChild(h("div", { class: "picker-empty small muted" }, "No sub-folders here. Use this folder as the destination."));
        }
        status.textContent = `Destination: ${path}`;
      } catch (err) {
        if (closed || isAbortError(err)) return;
        loading = false;
        if (isUnavailableError(err)) {
          list.replaceChildren(unavailableState({ title: "Cannot browse folders", reason: unavailableReason(err) }));
        } else {
          list.replaceChildren(
            h("div", { class: "error-state" }, h("div", { class: "error-title" }, "Could not list this folder"), h("div", { class: "error-detail" }, errorMessage(err))),
          );
        }
        status.textContent = `Destination: ${path}`;
      } finally {
        lifecycle.releaseController(request);
      }
    };

    const folderRow = (label: string, path: string, hint: string): HTMLElement => {
      const row = h(
        "button",
        { class: "picker-row", type: "button", role: "option" },
        iconSvg("folder", 18),
        h("span", { class: "picker-row-label" }, label),
        h("span", { class: "picker-row-hint small muted" }, hint),
      );
      row.addEventListener("dblclick", () => navigate(path));
      row.addEventListener("click", () => navigate(path));
      return row;
    };

    modal({
      within: ctx.root,
      title: options.title,
      body,
      wide: true,
      onClose: () => {
        closed = true;
        controller.abort();
        resolve(chosen);
      },
      actions: [
        { label: "Cancel", variant: "ghost", onClick: () => {} },
        {
          label: options.confirmLabel,
          variant: "primary",
          keepOpen: true,
          onClick: (closeDialog) => {
            if (loading) {
              error.textContent = "Still loading the folder, please wait.";
              return;
            }
            if (isExcluded(currentPath)) {
              error.textContent = "The destination cannot be inside the item being copied or moved.";
              return;
            }
            chosen = currentPath;
            closeDialog();
          },
        },
      ],
    });
    navigate(options.startPath);
  });
}

export interface FilePickerOptions {
  title: string;
  confirmLabel: string;
  startPath: string;
  /** What the app opens, as a file input's `accept`: name extensions (`.pdf`) and media types (`image/*`). Empty: every file. */
  accept: string;
  multiple: boolean;
}

/** How many entries of one folder the file picker lists. */
const FILE_PICKER_LIMIT = 2000;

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

/** Resolves with the files the person chose, or null when they closed the picker. */
export function pickFiles(ctx: AppContext, lifecycle: AppLifecycle, options: FilePickerOptions): Promise<FileEntry[] | null> {
  return new Promise((resolve) => {
    let chosen: FileEntry[] | null = null;
    let currentPath = options.startPath;
    let loading = false;
    let closed = false;
    let entries: FileEntry[] = [];
    let more = false;
    const selected = new Map<string, FileEntry>();
    const filtered = options.accept.trim() !== "";
    let everything = !filtered;
    let controller = lifecycle.trackController(new AbortController());
    let closeDialog: () => void = () => {};

    const crumbs = h("div", { class: "picker-crumbs" });
    const list = h("div", { class: "picker-list picker-files", role: "listbox", ariaLabel: "Files" });
    if (options.multiple) list.setAttribute("aria-multiselectable", "true");
    const status = h("div", { class: "picker-status small muted" });
    const error = h("div", { class: "form-error", role: "alert" });
    const every = filtered
      ? switchControl({
          label: "Show every file",
          onChange: (on) => {
            everything = on;
            render();
          },
        })
      : null;
    const foot = h("div", { class: "row picker-foot" }, status, every ? every.el : null);
    const body = h("div", { class: "col picker-body" }, crumbs, list, foot, error);

    const describe = (): void => {
      const names = [...selected.values()].map((entry) => entry.name);
      if (names.length === 0) {
        status.textContent = options.multiple ? "Choose one or more files" : "Choose a file";
      } else if (names.length === 1) {
        status.textContent = names[0] ?? "";
      } else {
        status.textContent = `${names.length} files chosen`;
      }
    };

    const confirm = (): boolean => {
      if (loading) {
        error.textContent = "Still loading the folder, please wait.";
        return false;
      }
      if (selected.size === 0) {
        error.textContent = options.multiple ? "Choose one or more files to open." : "Choose a file to open.";
        return false;
      }
      chosen = [...selected.values()];
      return true;
    };

    const navigate = (path: string): void => {
      currentPath = path;
      selected.clear();
      error.textContent = "";
      void load(path);
    };

    const folderRow = (label: string, path: string): HTMLElement => {
      const row = h(
        "button",
        { class: "picker-row", type: "button", role: "option" },
        iconSvg("folder", 18),
        h("span", { class: "picker-row-label" }, label),
      );
      row.addEventListener("click", () => navigate(path));
      return row;
    };

    const fileRow = (entry: FileEntry): HTMLElement => {
      const row = h(
        "button",
        { class: "picker-row", type: "button", role: "option", ariaSelected: selected.has(entry.path) },
        iconSvg(fileIcon(entry), 18),
        h("span", { class: "picker-row-label" }, entry.name),
        h("span", { class: "picker-row-hint small muted" }, formatBytes(entry.size)),
      );
      if (!entry.readable) {
        row.disabled = true;
        row.title = "Your account can only list this file";
        return row;
      }
      row.addEventListener("click", () => {
        error.textContent = "";
        if (options.multiple && selected.has(entry.path)) {
          selected.delete(entry.path);
        } else {
          if (!options.multiple) selected.clear();
          selected.set(entry.path, entry);
        }
        for (const other of list.querySelectorAll<HTMLElement>(".picker-row[data-path]")) {
          const on = selected.has(other.dataset.path ?? "");
          other.setAttribute("aria-selected", String(on));
          other.classList.toggle("is-selected", on);
        }
        describe();
      });
      row.addEventListener("dblclick", () => {
        if (!options.multiple || !selected.has(entry.path)) {
          if (!options.multiple) selected.clear();
          selected.set(entry.path, entry);
        }
        if (confirm()) closeDialog();
      });
      row.dataset.path = entry.path;
      row.classList.toggle("is-selected", selected.has(entry.path));
      return row;
    };

    const render = (): void => {
      clear(list);
      const parent = currentPath === "/" ? null : currentPath.slice(0, currentPath.lastIndexOf("/")) || "/";
      if (parent) list.appendChild(folderRow("..", parent));
      for (const entry of entries) if (entry.kind === "dir") list.appendChild(folderRow(entry.name, entry.path));
      let shown = 0;
      for (const entry of entries) {
        if (entry.kind !== "file" || !(everything || accepts(options.accept, entry))) continue;
        list.appendChild(fileRow(entry));
        shown += 1;
      }
      if (shown === 0) {
        const hidden = entries.some((entry) => entry.kind === "file");
        list.appendChild(
          h(
            "div",
            { class: "picker-empty small muted" },
            hidden && !everything ? "The files here are of other kinds. Show every file to see them." : "Files you put in this folder show here.",
          ),
        );
      }
      if (more) list.appendChild(h("div", { class: "picker-empty small muted" }, `The first ${FILE_PICKER_LIMIT} items of this folder are listed.`));
      describe();
    };

    const load = async (path: string): Promise<void> => {
      controller.abort();
      controller = lifecycle.trackController(new AbortController());
      const request = controller;
      loading = true;
      clear(list);
      clear(crumbs);
      status.textContent = "Loading files…";
      const crumbRoot = h("button", { class: "picker-crumb", type: "button" }, "Home");
      crumbRoot.addEventListener("click", () => navigate("/"));
      crumbs.appendChild(crumbRoot);
      let accumulated = "";
      for (const part of path.split("/").filter(Boolean)) {
        accumulated += `/${part}`;
        const target = accumulated;
        const crumb = h("button", { class: "picker-crumb", type: "button" }, part);
        crumb.addEventListener("click", () => navigate(target));
        crumbs.appendChild(h("span", { class: "picker-crumb-sep" }, "/"));
        crumbs.appendChild(crumb);
      }
      try {
        const items: FileEntry[] = [];
        let total = 0;
        for (let page = 1; items.length < FILE_PICKER_LIMIT; page++) {
          const listing = await ctx.api.get<FileListing>(
            "/api/files",
            { path, page, perPage: 500, sort: "name", order: "asc" },
            { signal: request.signal },
          );
          const got = Array.isArray(listing?.items) ? listing.items : [];
          items.push(...got);
          total = Number(listing?.total) || items.length;
          if (got.length === 0 || items.length >= total) break;
        }
        if (closed) return;
        loading = false;
        entries = items.slice(0, FILE_PICKER_LIMIT);
        more = total > entries.length;
        render();
      } catch (err) {
        if (closed || isAbortError(err)) return;
        loading = false;
        entries = [];
        if (isUnavailableError(err)) {
          list.replaceChildren(unavailableState({ title: "Cannot browse files", reason: unavailableReason(err) }));
        } else {
          list.replaceChildren(
            h("div", { class: "error-state" }, h("div", { class: "error-title" }, "Could not list this folder"), h("div", { class: "error-detail" }, errorMessage(err))),
          );
        }
        describe();
      } finally {
        lifecycle.releaseController(request);
      }
    };

    closeDialog = modal({
      within: ctx.root,
      title: options.title,
      body,
      wide: true,
      onClose: () => {
        closed = true;
        controller.abort();
        resolve(chosen);
      },
      actions: [
        { label: "Cancel", variant: "ghost", onClick: () => {} },
        {
          label: options.confirmLabel,
          variant: "primary",
          keepOpen: true,
          onClick: (close) => {
            if (confirm()) close();
          },
        },
      ],
    });
    navigate(options.startPath);
  });
}
