// The Quick access page: your locations and pinned folders, and the files you
// opened last. A new File Station window and a new tab start here.

import { h } from "../../core/dom";
import { relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import type { FileRoot } from "../../core/types";
import { placeName } from "./explorer";
import type { RecentFile } from "./marks";
import { parentPath } from "./types";

export interface QuickPageHost {
  icon(file: RecentFile, size: number): Element;
  openFolder(path: string, newTab: boolean): void;
  openFile(file: RecentFile): void;
  folderMenu(path: string, event: MouseEvent): void;
  fileMenu(file: RecentFile, event: MouseEvent): void;
  clearRecents(): void;
}

function rootIcon(root: FileRoot): string {
  if (root.kind === "home") return "home";
  if (root.kind === "server") return "disk";
  return root.group ? "users" : "share";
}

function rootDetail(root: FileRoot): string {
  if (root.kind === "home") return "Your own files";
  if (root.kind === "server") return "The server's folders, as root";
  return root.group ? `Workspace of ${root.group}` : root.perms === "read" ? "Shared folder, read only" : "Shared folder";
}

export function quickPage(host: QuickPageHost, roots: FileRoot[], pins: string[], recents: RecentFile[] | null): HTMLElement {
  const folder = (path: string, name: string, icon: string, detail: string): HTMLElement => {
    const button = h(
      "button",
      { class: "fx-quick-folder", type: "button", title: path, dataset: { path } },
      h("span", { class: "fx-quick-icon" }, iconSvg(icon, 22)),
      h("span", { class: "fx-quick-text" }, h("span", { class: "fx-quick-name" }, name), h("span", { class: "fx-quick-detail" }, detail)),
    );
    button.addEventListener("click", (event) => host.openFolder(path, event.ctrlKey || event.metaKey));
    button.addEventListener("auxclick", (event) => {
      if (event.button !== 1) return;
      event.preventDefault();
      host.openFolder(path, true);
    });
    button.addEventListener("contextmenu", (event) => {
      event.preventDefault();
      event.stopPropagation();
      host.folderMenu(path, event);
    });
    return button;
  };
  const pinned = pins.filter((pin) => !roots.some((root) => root.path === pin));
  const page = h(
    "div",
    { class: "fx-quick" },
    h("h3", { class: "fx-quick-head" }, "Folders"),
    h(
      "div",
      { class: "fx-quick-folders" },
      ...roots.map((root) => folder(root.path, root.name, rootIcon(root), rootDetail(root))),
      ...pinned.map((pin) => folder(pin, placeName(pin, roots), "pin", parentPath(pin) === "/" ? "In Home" : `In ${parentPath(pin)}`)),
    ),
  );
  if (recents === null) return page;

  const head = h("h3", { class: "fx-quick-head" }, "Recent files");
  if (recents.length === 0) {
    page.append(head, h("p", { class: "fx-quick-empty" }, "Files you open show up here."));
    return page;
  }
  const clear = h("button", { class: "btn btn-ghost btn-sm", type: "button" }, "Clear");
  clear.addEventListener("click", () => host.clearRecents());
  const list = h("div", { class: "fx-quick-files", role: "list", ariaLabel: "Recent files" });
  for (const file of recents) {
    const where = parentPath(file.path);
    const row = h(
      "button",
      { class: "fx-quick-file", type: "button", title: file.path, dataset: { path: file.path } },
      h("span", { class: "fx-icon" }, host.icon(file, 18)),
      h("span", { class: "fx-quick-name" }, file.name),
      h("span", { class: "fx-quick-where" }, where === "/" ? "Home" : where),
      h("span", { class: "fx-quick-when" }, relativeTime(file.openedAt)),
    );
    row.addEventListener("click", () => host.openFile(file));
    row.addEventListener("contextmenu", (event) => {
      event.preventDefault();
      event.stopPropagation();
      host.fileMenu(file, event);
    });
    list.appendChild(h("div", { role: "listitem" }, row));
  }
  page.append(h("div", { class: "fx-quick-bar" }, head, clear), list);
  return page;
}
