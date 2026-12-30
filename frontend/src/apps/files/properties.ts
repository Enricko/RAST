// The Properties dialog (Alt+Enter): what Explorer shows on its General tab —
// type, location, size (a folder's contents are counted, with a limit),
// dates and permissions. Everything is rendered as text.

import type { AppContext } from "../../core/app";
import { h } from "../../core/dom";
import { formatBytes, formatDateTime } from "../../core/format";
import type { FileEntry, FileListing } from "../../core/types";
import { copyText, modal, type DialogSession } from "../../core/ui";
import { fileCategory, itemCount, totalFileBytes, typeLabel } from "./explorer";
import { fileTypeIcon } from "./explorer-icons";
import { listingItems, parentPath } from "./types";

/** How much of a folder tree the dialog reads before it says "at least". */
const COUNT_LIMIT_ENTRIES = 5000;
const COUNT_LIMIT_FOLDERS = 400;
const PAGE = 500;

interface FolderTotals {
  bytes: number;
  files: number;
  folders: number;
  partial: boolean;
}

/** Add up what is inside `folders`, reading at most a few thousand entries. */
async function countContents(ctx: AppContext, folders: string[], signal: AbortSignal): Promise<FolderTotals> {
  const totals: FolderTotals = { bytes: 0, files: 0, folders: 0, partial: false };
  const queue = [...folders];
  let seen = 0;
  let visited = 0;
  while (queue.length > 0) {
    if (signal.aborted) break;
    if (visited >= COUNT_LIMIT_FOLDERS || seen >= COUNT_LIMIT_ENTRIES) {
      totals.partial = true;
      break;
    }
    const folder = queue.shift() as string;
    visited += 1;
    let page = 1;
    for (;;) {
      let listing: FileListing;
      try {
        listing = await ctx.api.get<FileListing>("/api/files", { path: folder, page, perPage: PAGE, sort: "name", order: "asc" }, { signal });
      } catch {
        totals.partial = true;
        break;
      }
      const items = listingItems(listing);
      for (const item of items) {
        seen += 1;
        if (item.kind === "dir") {
          totals.folders += 1;
          queue.push(item.path);
        } else {
          totals.files += 1;
          totals.bytes += item.size || 0;
        }
      }
      const total = typeof listing.total === "number" ? listing.total : items.length;
      if (items.length === 0 || page * PAGE >= total || seen >= COUNT_LIMIT_ENTRIES) {
        if (page * PAGE < total) totals.partial = true;
        break;
      }
      page += 1;
    }
  }
  return totals;
}

function row(label: string, value: Node | string): HTMLElement[] {
  return [h("dt", {}, label), h("dd", {}, value)];
}

export interface PropertiesOptions {
  /** Items the dialog is about; empty means `folder` itself. */
  entries: FileEntry[];
  /** The folder shown when nothing is selected (its listing total too). */
  folder?: { path: string; name: string; itemCount: number };
  /** A label for where an item lives, e.g. "Home" or a shared folder. */
  locationLabel?: (path: string) => string;
  /** Keep the dialog with its window. */
  session?: DialogSession;
}

export function openProperties(ctx: AppContext, options: PropertiesOptions): void {
  const controller = new AbortController();
  const body = h("div", { class: "fx-props" });
  const entries = options.entries;
  const single = entries.length === 1 ? entries[0] : undefined;
  const folderTargets = single
    ? single.kind === "dir"
      ? [single.path]
      : []
    : entries.length > 1
      ? entries.filter((entry) => entry.kind === "dir").map((entry) => entry.path)
      : options.folder
        ? [options.folder.path]
        : [];

  let title: string;
  const head = h("div", { class: "fx-props-head" });
  if (single) {
    title = `${single.name} Properties`;
    head.append(fileTypeIcon(fileCategory(single), 40), h("div", { class: "fx-props-name" }, single.name));
  } else if (entries.length > 1) {
    title = "Properties";
    head.append(fileTypeIcon("file", 40), h("div", { class: "fx-props-name" }, `${itemCount(entries.length)}`));
  } else {
    const folder = options.folder ?? { path: "/", name: "Home", itemCount: 0 };
    title = `${folder.name} Properties`;
    head.append(fileTypeIcon("folder", 40), h("div", { class: "fx-props-name" }, folder.name));
  }
  body.appendChild(head);

  const dl = h("dl", { class: "kv fx-props-kv" });
  const sizeValue = h("span", {});
  const containsValue = h("span", {});
  const location = (path: string) => {
    const parent = parentPath(path);
    return options.locationLabel ? options.locationLabel(parent) : parent;
  };

  if (single) {
    dl.append(...row("Type", typeLabel(single)));
    if (single.kind === "file" && single.mime) dl.append(...row("Content type", single.mime));
    dl.append(...row("Location", location(single.path)));
    dl.append(...row("Path", h("span", { class: "mono" }, single.path)));
    dl.append(...row("Size", single.kind === "dir" ? sizeValue : `${formatBytes(single.size)} (${single.size.toLocaleString()} bytes)`));
    if (single.kind === "dir") dl.append(...row("Contains", containsValue));
    dl.append(...row("Modified", formatDateTime(single.modifiedAt)));
    if (single.server) {
      dl.append(...row("Owner", `${single.server.owner} · group ${single.server.group}`));
      dl.append(...row("Mode", single.server.mode));
      if (single.server.link) dl.append(...row("Link to", single.server.link));
    } else {
      dl.append(
        ...row(
          "Attributes",
          [single.readable ? "Can read" : "Cannot read", single.writable ? "Can change" : "Read-only"].join(" · "),
        ),
      );
    }
  } else if (entries.length > 1) {
    const folders = entries.filter((entry) => entry.kind === "dir").length;
    const files = entries.length - folders;
    dl.append(...row("Selected", `${files.toLocaleString()} file(s), ${folders.toLocaleString()} folder(s)`));
    const parents = new Set(entries.map((entry) => parentPath(entry.path)));
    dl.append(...row("Location", parents.size === 1 ? location(entries[0]?.path ?? "/") : "Several folders"));
    dl.append(...row("Size", folders > 0 ? sizeValue : formatBytes(totalFileBytes(entries))));
    if (folders > 0) dl.append(...row("Contains", containsValue));
    const readOnly = entries.filter((entry) => !entry.writable).length;
    if (readOnly > 0) dl.append(...row("Attributes", `${readOnly} read-only`));
  } else if (options.folder) {
    dl.append(...row("Type", "File folder"));
    dl.append(...row("Path", h("span", { class: "mono" }, options.folder.path)));
    dl.append(...row("Size", sizeValue));
    dl.append(...row("Contains", containsValue));
  }
  body.appendChild(dl);

  if (folderTargets.length > 0) {
    sizeValue.textContent = "Calculating…";
    containsValue.textContent = "Calculating…";
    const ownBytes = entries.length > 1 ? totalFileBytes(entries) : 0;
    const ownFiles = entries.length > 1 ? entries.filter((entry) => entry.kind === "file").length : 0;
    void countContents(ctx, folderTargets, controller.signal).then((totals) => {
      if (controller.signal.aborted) return;
      const more = totals.partial ? "at least " : "";
      const bytes = totals.bytes + ownBytes;
      sizeValue.textContent = `${more}${formatBytes(bytes)} (${bytes.toLocaleString()} bytes)`;
      containsValue.textContent = `${more}${(totals.files + ownFiles).toLocaleString()} files, ${totals.folders.toLocaleString()} folders`;
    });
  }

  const actions: Parameters<typeof modal>[0]["actions"] = [];
  const copyTarget = single?.path ?? (entries.length === 0 ? options.folder?.path : undefined);
  if (copyTarget) {
    actions.push({
      label: "Copy path",
      variant: "ghost",
      keepOpen: true,
      onClick: async () => {
        const ok = await copyText(copyTarget);
        if (ok) ctx.toast.success("Path copied");
        else ctx.toast.warning("Could not copy the path");
      },
    });
  }
  actions.push({ label: "OK", variant: "primary", onClick: () => undefined });
  modal({ title, body, actions, within: ctx.root, onClose: () => controller.abort(), ...(options.session ? { session: options.session } : {}) });
}
