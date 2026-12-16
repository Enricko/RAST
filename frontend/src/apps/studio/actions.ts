// What can be done with an app from the list and from its own page.

import { iconSvg } from "../../core/icons";
import { h } from "../../core/dom";
import { confirmDialog, contextMenu, copyText, type ContextMenuEntry } from "../../core/ui";
import { joinPath } from "../files/types";
import { revealParams } from "../files/reveal";
import { addresses, type ProjectView } from "./model";
import type { Studio } from "./studio";

/**
 * The folder in VS Code when the account has it, else in File Station (VS
 * Code opens Home and shared folders: a Server folder opens in File Station).
 */
export function openFolder(studio: Studio, p: ProjectView): void {
  const { ctx } = studio;
  if (!p.onServer && ctx.desktop.apps().some((app) => app.id === "vscode")) ctx.openApp("vscode", { root: p.folder });
  else ctx.openApp("files", { path: p.folder });
}

/** A file of the project in Notepad (the first app that opens text), else in File Station. */
export function openFile(studio: Studio, p: ProjectView, name: string): void {
  const { ctx } = studio;
  const path = joinPath(p.folder, name);
  const editor = ctx.desktop.apps().find((app) => app.opens?.includes("text"));
  if (editor) ctx.openApp(editor.id, { path });
  else ctx.openApp("files", revealParams(path));
}

export async function packageApp(studio: Studio, id: string, version?: string): Promise<{ package: unknown; project: ProjectView }> {
  const res = await studio.ctx.api.post<{ package: { version: string }; project: ProjectView }>(studio.path(id, "/package"), version ? { version } : {});
  studio.keep(res.project);
  studio.ctx.toast.success(`${res.project.name} (${res.package.version}) is on the desktop as an app.`);
  return res;
}

export async function takeOffline(studio: Studio, p: ProjectView): Promise<void> {
  const ok = await confirmDialog({
    within: studio.ctx.root,
    title: `Take ${p.name} offline?`,
    message: `It stops and its addresses close. Its deployments, variables, data and database stay, and Deploy brings it back.`,
    confirmLabel: "Take offline",
  });
  if (!ok) return;
  await studio.change(p.id, "/undeploy");
  studio.ctx.toast.success(`${p.name} is offline.`);
}

export async function deleteApp(studio: Studio, p: ProjectView): Promise<void> {
  const database = p.database ?? p.nextDatabase;
  const previews = studio.projects().filter((one) => one.previewOf === p.id).length;
  const withPreviews = previews === 0 ? "" : previews === 1 ? " Its preview goes too." : ` Its ${previews} previews go too.`;
  const ok = await confirmDialog({
    within: studio.ctx.root,
    title: `Delete ${p.name}?`,
    message: `This stops the app and deletes its deployments, its variables and what it saved in its data folder (/data).${withPreviews} ${p.gitUrl ? "The repository" : `Your project in ${p.folder}`}${database ? ` and the database ${database.name}` : ""} ${database ? "stay as they are" : "stays as it is"}.`,
    confirmLabel: "Delete",
    danger: true,
  });
  if (!ok) return;
  await studio.ctx.api.request("DELETE", studio.path(p.id));
  studio.forget(p.id);
  studio.ctx.toast.success(`${p.name} is deleted.`);
}

/** Web Apps runs the app again, instead of the app package that runs it. */
export async function takeBack(studio: Studio, p: ProjectView): Promise<void> {
  const who = p.runByName ?? "the app package";
  const next = p.folder || p.gitUrl ? "Its next deployment uses the settings and variables Web Apps has for it." : "It has no folder here: what is live keeps running, and a new deployment needs a web app made from a folder or a repository.";
  const ok = await confirmDialog({
    within: studio.ctx.root,
    title: `Take ${p.name} back?`,
    message: `Web Apps runs it again and ${who} has no more say in it. It stays online as it is now. ${next}`,
    confirmLabel: "Take back",
  });
  if (!ok) return;
  await studio.change(p.id, "/take-back");
  studio.ctx.toast.success(`Web Apps runs ${p.name} again.`);
}

/** The "⋯" button of an app. */
export function moreButton(studio: Studio, current: () => ProjectView | undefined): HTMLButtonElement {
  const button = h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: "More", ariaLabel: "More" }, iconSvg("more", 16));
  button.addEventListener("click", (event) => {
    event.stopPropagation();
    const p = current();
    if (!p) return;
    const { ctx } = studio;
    const at = button.getBoundingClientRect();
    const busy = p.status === "deploying";
    const [address] = addresses(p, window.location.origin);
    const live = p.deployed && !p.stopped;
    const items: ContextMenuEntry[] = [];
    if (address) {
      items.push(
        { label: "Open in a new tab", icon: "external", onClick: () => void window.open(address.url, "_blank", "noopener") },
        { label: "Copy the address", icon: "copy", onClick: () => void copyText(address.url).then((ok) => ok && ctx.toast.success(`Copied ${address.url}`)) },
      );
    }
    if (p.gitUrl) items.push({ label: "Open the repository", icon: "external", onClick: () => void window.open(p.gitUrl, "_blank", "noopener") }, "separator");
    else if (p.folder) items.push({ label: "Open the folder", icon: "folder", onClick: () => openFolder(studio, p) }, "separator");
    if (p.runBy) {
      // Everything else is done in the app that runs it.
      items.push({ label: "Take it back…", icon: "restore", disabled: busy, onClick: () => studio.act(null, () => takeBack(studio, p)) });
      contextMenu(at.left, at.bottom, items, { ariaLabel: `${p.name}: actions`, anchor: button });
      return;
    }
    if (p.deployed) {
      items.push(
        live
          ? { label: "Stop", icon: "stop", disabled: busy, onClick: () => studio.act(null, () => studio.change(p.id, "/stop")) }
          : { label: "Start", icon: "play", disabled: busy, onClick: () => studio.act(null, () => studio.change(p.id, "/start")) },
      );
    }
    items.push({ label: p.packageId ? "Update its desktop app" : "Add to the desktop as an app", icon: "package", disabled: busy, onClick: () => studio.act(null, () => packageApp(studio, p.id)) }, "separator");
    if (p.deployed) items.push({ label: "Take offline…", icon: "wifiOff", disabled: busy, onClick: () => studio.act(null, () => takeOffline(studio, p)) });
    items.push({ label: "Delete…", icon: "trash", danger: true, disabled: busy, onClick: () => studio.act(null, () => deleteApp(studio, p)) });
    contextMenu(at.left, at.bottom, items, { ariaLabel: `${p.name}: actions`, anchor: button });
  });
  return button;
}
