// The column view, as in the Finder: the folders above the one you are in to
// its left, and what the selected folder holds to its right. File Station
// draws the middle column itself, with everything its items can do.

import type { ApiClient } from "../../core/api";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import type { FileEntry, FileListing, FileRoot } from "../../core/types";
import { rootOf, sameEntries, sortExplorer, type ExplorerSortKey } from "./explorer";
import { joinPath, listingItems } from "./types";

const COLUMN_ITEMS = 500;
/** Lists kept for going back and forth. */
const MOST_LISTS = 60;

type Column = { items: FileEntry[]; total: number } | "error";

export interface ColumnHost {
  api: ApiClient;
  roots(): FileRoot[];
  sort(): { key: ExplorerSortKey; order: "asc" | "desc" };
  icon(entry: FileEntry): Element;
  /** Show `folder` with `entry` selected in it. */
  select(folder: string, entry: FileEntry): Promise<void>;
  open(entry: FileEntry): void;
  menu(folder: string, entry: FileEntry, event: MouseEvent): void;
}

/** The folders from the location's top down to `path`, itself last. */
export function columnPaths(path: string, roots: FileRoot[]): string[] {
  const top = rootOf(path, roots)?.path ?? "/";
  const rest = path.slice(top === "/" ? 1 : top.length + 1);
  const paths = [top];
  for (const part of path === top ? [] : rest.split("/").filter(Boolean)) paths.push(joinPath(paths.at(-1) ?? "/", part));
  return paths;
}

export class Columns {
  private readonly lists = new Map<string, Column>();
  private readonly scrolls = new Map<string, number>();
  private readonly asking = new Set<string>();
  /** The columns in view beside the middle one, and the folder open in each. */
  private readonly shown = new Map<string, { el: HTMLElement; open: string | null }>();

  constructor(private readonly host: ColumnHost) {}

  /** What is known about a folder, sorted as the view is. */
  known(path: string): FileEntry[] | null {
    const list = this.lists.get(path);
    if (!list || typeof list === "string" || list.total > list.items.length) return null;
    return this.sorted(list.items);
  }

  /** The station listed this folder itself. */
  keep(path: string, items: FileEntry[], total: number): void {
    this.lists.delete(path);
    this.lists.set(path, { items, total });
    while (this.lists.size > MOST_LISTS) this.lists.delete([...this.lists.keys()][0] ?? "");
  }

  /** Something changed in these folders: a column in view reads its own again. */
  stale(paths: string[]): void {
    for (const path of new Set(paths)) {
      if (this.shown.get(path)?.el.isConnected) void this.load(path);
      else this.lists.delete(path);
    }
  }

  forget(): void {
    this.lists.clear();
  }

  /** The whole view around `middle`, the column of `path`. */
  render(path: string, middle: HTMLElement, selected: FileEntry | null): HTMLElement {
    const chain = columnPaths(path, this.host.roots());
    const view = h("div", { class: "fx-columns" });
    this.shown.clear();
    chain.slice(0, -1).forEach((folder, index) => view.appendChild(this.column(folder, chain[index + 1] ?? null)));
    middle.classList.add("fx-column", "is-here");
    middle.dataset.drop = path;
    view.append(middle, this.peek(selected));
    return view;
  }

  /** The column right of the middle one: what the selected folder holds. */
  peek(selected: FileEntry | null): HTMLElement {
    if (selected?.kind !== "dir") return h("div", { class: "fx-column-peek", hidden: true });
    const column = this.column(selected.path, null);
    column.classList.add("fx-column-peek");
    return column;
  }

  private sorted(items: FileEntry[]): FileEntry[] {
    const { key, order } = this.host.sort();
    return sortExplorer(items, key, order);
  }

  private column(folder: string, open: string | null): HTMLElement {
    const el = h("div", { class: "fx-column", role: "group", ariaLabel: folder, dataset: { drop: folder } });
    this.shown.set(folder, { el, open });
    const list = this.lists.get(folder);
    if (list === undefined) {
      void this.load(folder);
      el.appendChild(h("div", { class: "fx-column-note" }, "Loading…"));
      return el;
    }
    if (list === "error") {
      el.appendChild(h("div", { class: "fx-column-note" }, "Open this folder to try again."));
      return el;
    }
    if (list.items.length === 0) el.appendChild(h("div", { class: "fx-column-note" }, "Empty folder"));
    for (const entry of this.sorted(list.items)) el.appendChild(this.item(folder, entry, entry.path === open));
    if (list.total > list.items.length) {
      el.appendChild(h("div", { class: "fx-column-note" }, `and ${(list.total - list.items.length).toLocaleString()} more: open the folder`));
    }
    el.addEventListener("scroll", () => this.scrolls.set(folder, el.scrollTop), { passive: true });
    queueMicrotask(() => {
      const before = this.scrolls.get(folder);
      if (before !== undefined) el.scrollTop = before;
      // Up and down only: sideways the last column stays in view.
      const here = el.querySelector<HTMLElement>(".is-open");
      if (!here) return;
      const top = here.offsetTop - el.offsetTop;
      if (top < el.scrollTop || top + here.offsetHeight > el.scrollTop + el.clientHeight) el.scrollTop = top - el.clientHeight / 2;
    });
    return el;
  }

  private item(folder: string, entry: FileEntry, open: boolean): HTMLElement {
    const el = h(
      "div",
      {
        class: `fx-column-item${open ? " is-open" : ""}`,
        title: entry.name,
        dataset: entry.kind === "dir" ? { path: entry.path, drop: entry.path } : { path: entry.path },
      },
      h("span", { class: "fx-icon" }, this.host.icon(entry)),
      h("span", { class: "fx-label" }, entry.name),
      entry.kind === "dir" ? iconSvg("chevronRight", 11) : null,
    );
    // The second click of a double-click opens it: by then the first one may
    // have drawn the columns anew.
    el.addEventListener("click", (event) => {
      event.stopPropagation();
      if (event.detail >= 2) this.host.open(entry);
      else void this.host.select(folder, entry);
    });
    el.addEventListener("contextmenu", (event) => {
      event.preventDefault();
      event.stopPropagation();
      this.host.menu(folder, entry, event);
    });
    return el;
  }

  private async load(folder: string): Promise<void> {
    if (this.asking.has(folder)) return;
    this.asking.add(folder);
    const before = this.lists.get(folder);
    try {
      const listing = await this.host.api.get<FileListing>("/api/files", { path: folder, page: 1, perPage: COLUMN_ITEMS, sort: "name", order: "asc" });
      const items = listingItems(listing);
      this.keep(folder, items, typeof listing?.total === "number" ? listing.total : items.length);
    } catch {
      this.lists.set(folder, "error");
    }
    this.asking.delete(folder);
    // Only this column is drawn anew, and only when it changed: a click may be
    // on its way.
    const at = this.shown.get(folder);
    const now = this.lists.get(folder);
    if (!at?.el.isConnected || (typeof before === "object" && typeof now === "object" && sameEntries(before.items, now.items))) return;
    const next = this.column(folder, at.open);
    if (at.el.classList.contains("fx-column-peek")) next.classList.add("fx-column-peek");
    at.el.replaceWith(next);
  }
}
