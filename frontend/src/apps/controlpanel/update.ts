// Control Panel → Update: this RAST, the latest release on GitHub and its
// notes, and one button that installs it (through the root terminal helper;
// RAST restarts on the way and this page follows along).

import { apiErrorMessage } from "../../core/api";
import { h } from "../../core/dom";
import { formatDateTime, relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { getRealtime } from "../../core/realtime";
import type { UpdateView } from "../../core/types";
import { confirmDialog, copyText } from "../../core/ui";
import type { TabRenderContext } from "./common";
import { hint, panelSection, valueRow } from "./panel";

/** While an install runs: how often the page asks how it goes. */
const FOLLOW_MS = 3000;

export async function renderUpdateTab(tab: TabRenderContext): Promise<(() => void) | void> {
  const { ctx, host, actions } = tab;
  host.replaceChildren();
  actions.replaceChildren();
  let disposed = false;
  let view: UpdateView | null = null;
  let follow: number | undefined;
  // The install restarts RAST: requests fail for a moment.
  let restarting = false;

  const content = h("div", { class: "syn-body" });
  host.append(h("div", { class: "syn-page" }, content));

  async function load(): Promise<void> {
    try {
      view = await ctx.api.get<UpdateView>("/api/system/update");
      restarting = false;
    } catch (error) {
      if (!view?.running) {
        if (!disposed) content.replaceChildren(h("div", { class: "error-state" }, h("div", { class: "error-title" }, "Could not load updates"), h("div", { class: "error-detail" }, apiErrorMessage(error))));
        return;
      }
      restarting = true;
    }
    if (disposed) return;
    render();
    schedule();
  }

  function schedule(): void {
    if (follow !== undefined) window.clearTimeout(follow);
    follow = undefined;
    if (disposed || !(view?.running || restarting)) return;
    follow = window.setTimeout(() => void load(), FOLLOW_MS);
  }

  async function post(path: string): Promise<void> {
    try {
      view = await ctx.api.post<UpdateView>(path);
      render();
      schedule();
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
      void load();
    }
  }

  async function install(): Promise<void> {
    const to = view?.latest?.version;
    if (!to) return;
    const ok = await confirmDialog({
      session: ctx.dialog("update-install", { to }),
      title: `Update to RAST ${to}`,
      message: "RAST backs up its database, installs the new version and restarts. Open windows reconnect by themselves; reload the page afterwards to use the new version.",
      confirmLabel: "Update now",
    });
    if (ok) await post("/api/system/update/install");
  }

  async function restartHelper(): Promise<void> {
    const sessions = view?.helper.sessions ?? 0;
    const ok = await confirmDialog({
      session: ctx.dialog("update-helper"),
      title: "Restart the root terminal helper",
      message: sessions
        ? `The helper starts again on RAST ${view?.current}. Its ${sessions} open root shell${sessions === 1 ? "" : "s"} close.`
        : `The helper starts again on RAST ${view?.current}.`,
      confirmLabel: "Restart helper",
      danger: sessions > 0,
    });
    if (!ok) return;
    try {
      await ctx.api.post("/api/system/update/helper-restart");
      ctx.toast.success("The helper is restarting.");
      window.setTimeout(() => void load(), 2500);
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  function render(): void {
    if (!view) return;
    const v = view;
    const page = ctx.store.get().version;
    const blocks: Array<HTMLElement | null> = [];

    // This page runs an older RAST than the server: a reload brings it.
    if (page && page !== v.current && !v.running) {
      blocks.push(
        h(
          "div",
          { class: "banner banner-info update-reload" },
          h("span", {}, `RAST ${v.current} is running. Reload the page to use it.`),
          h("button", { class: "btn btn-sm btn-primary", type: "button", onClick: () => window.location.reload() }, "Reload"),
        ),
      );
    }
    blocks.push(statusSection(v));
    if (v.available && v.latest && !v.running) blocks.push(notesSection(v));
    if (!v.helper.on) {
      blocks.push(
        panelSection("Update helper", [
          hint("A small background service on the server lets RAST install updates for you from this page. It is off here, so updates install on the server itself."),
          valueRow("Status", "Off"),
          valueRow(
            "Command to run on the server",
            h("span", { class: "row wrap update-row-command" }, h("code", {}, v.command), h("button", { class: "btn btn-ghost btn-sm", type: "button", onClick: () => void copyText(v.command).then((done) => done && ctx.toast.success("Copied.")) }, "Copy")),
          ),
        ]),
      );
    } else if (v.helper.version && v.helper.version !== v.current && !v.running) {
      blocks.push(
        panelSection("Update helper", [
          hint("The background service that installs updates still runs an older RAST. Restart it so it matches."),
          valueRow("Helper version", v.helper.version, h("button", { class: "btn btn-sm", type: "button", onClick: () => void restartHelper() }, "Restart helper")),
        ]),
      );
    }
    if (v.last && !v.running) blocks.push(lastSection(v.last));
    content.replaceChildren(...blocks.filter((b): b is HTMLElement => b !== null));
  }

  function statusSection(v: UpdateView): HTMLElement {
    let status: string;
    let detail: string;
    const buttons: HTMLElement[] = [];
    if (v.running) {
      status = restarting ? `RAST is restarting on ${v.running.to}…` : `Installing RAST ${v.running.to}…`;
      detail = `Started by ${v.running.username} ${relativeTime(v.running.startedAt)}. This page follows along.`;
    } else if (v.available && v.latest) {
      status = `RAST ${v.latest.version} is available`;
      detail = `Released ${v.latest.publishedAt ? relativeTime(Date.parse(v.latest.publishedAt)) : "recently"}.`;
      buttons.push(h("button", { class: "btn btn-primary", type: "button", disabled: !v.helper.on, onClick: () => void install() }, iconSvg("download", 15), h("span", {}, "Update now")));
    } else if (v.latest) {
      status = "RAST is up to date";
      detail = v.checkError
        ? `The last look for a newer release failed: ${v.checkError}`
        : "You have the newest release.";
    } else {
      status = v.checkError ? "RAST could not look for updates" : "RAST has not looked for updates yet";
      detail = v.checkError ?? "Check now to ask for the newest release.";
    }
    const checked = v.checkedAt
      ? `${relativeTime(v.checkedAt)}${v.checkError ? " (that look failed)" : ""}`
      : "Not yet";
    if (!v.running) {
      const check = h("button", { class: "btn btn-sm", type: "button" }, iconSvg("refresh", 13), h("span", {}, "Check now"));
      check.addEventListener("click", () => {
        (check as HTMLButtonElement).disabled = true;
        void post("/api/system/update/check");
      });
      buttons.push(check);
    }
    return panelSection("Version", [
      hint("Install new versions of RAST for fixes and new features. The database is backed up first, and RAST restarts for a moment."),
      valueRow("Installed", v.current),
      valueRow("Status", v.running ? h("span", { class: "row" }, h("span", { class: "spinner" }), status) : status),
      valueRow("Details", detail),
      valueRow("Last checked", h("span", { title: v.checkError ?? "" }, checked)),
      valueRow("Checks automatically", `Every ${v.checkEveryHours} hours`),
      buttons.length ? h("div", { class: "syn-toolbar" }, ...buttons) : null,
    ]);
  }

  function notesSection(v: UpdateView): HTMLElement {
    const latest = v.latest!;
    return panelSection(
      `What's new in ${latest.version}`,
      [hint("The changes this update brings, so you know what to expect."), releaseNotes(latest.notes)],
      { aside: latest.url ? h("a", { class: "btn btn-ghost btn-sm", href: latest.url, target: "_blank", rel: "noopener noreferrer" }, "On GitHub") : null },
    );
  }

  function lastSection(last: NonNullable<UpdateView["last"]>): HTMLElement {
    const line = last.ok
      ? `Updated from ${last.from} to ${last.to} by ${last.username}`
      : `Updating to ${last.to} failed: ${last.detail}`;
    const row = h(
      "div",
      { class: `update-last${last.ok ? "" : " is-failed"}` },
      iconSvg(last.ok ? "check" : "warning", 14),
      h("span", { class: "small", title: formatDateTime(last.finishedAt) }, `${line} · ${relativeTime(last.finishedAt)}`),
    );
    const children: Node[] = [hint("What happened the last time RAST was updated here."), row];
    if (last.output) children.push(h("details", { class: "update-output" }, h("summary", { class: "small muted" }, "Output"), h("pre", {}, last.output)));
    return panelSection("Last update", children);
  }

  await load();
  const realtime = getRealtime(ctx.events);
  const unsubscribers = [
    realtime.on("system.update", () => void load()),
    realtime.onResync(() => void load()),
  ];
  return () => {
    disposed = true;
    if (follow !== undefined) window.clearTimeout(follow);
    for (const unsubscribe of unsubscribers) unsubscribe();
  };
}

/** Sections of release notes about installing by hand: the Update page
 *  installs for you, so its notes stop there. */
const INSTALL_SECTIONS = /^(install(ation)?|release assets|verification|runtime verification|provenance|checksums?)$/i;

/** A release's Markdown notes as plain elements: headings, lists,
 *  paragraphs, code blocks, `code`, **bold** and links (no HTML from the
 *  notes). */
export function releaseNotes(markdown: string): HTMLElement {
  const root = h("div", { class: "update-notes-body" });
  let list: HTMLElement | null = null;
  let paragraph: string[] = [];
  let code: string[] | null = null;
  const flush = (): void => {
    if (paragraph.length) root.appendChild(h("p", {}, ...inline(paragraph.join(" "))));
    paragraph = [];
  };
  for (const raw of markdown.replace(/\r/g, "").split("\n")) {
    const line = raw.trimEnd();
    if (/^\s*```/.test(line)) {
      if (code) {
        root.appendChild(h("pre", {}, code.join("\n")));
        code = null;
      } else {
        flush();
        list = null;
        code = [];
      }
      continue;
    }
    if (code) {
      code.push(raw);
      continue;
    }
    const heading = /^(#{1,6})\s+(.*)$/.exec(line);
    const item = /^\s*[-*+]\s+(.*)$/.exec(line);
    if (heading) {
      flush();
      list = null;
      const title = (heading[2] ?? "").trim();
      if (INSTALL_SECTIONS.test(title)) break;
      root.appendChild(h((heading[1] ?? "").length <= 2 ? "h4" : "h5", {}, ...inline(title)));
    } else if (item) {
      flush();
      if (!list) {
        list = h("ul", {});
        root.appendChild(list);
      }
      list.appendChild(h("li", {}, ...inline(item[1] ?? "")));
    } else if (!line.trim()) {
      flush();
      list = null;
    } else if (list && /^\s{2,}\S/.test(raw)) {
      // A list item's next line.
      list.lastElementChild?.append(" ", ...inline(line.trim()));
    } else {
      list = null;
      paragraph.push(line.trim());
    }
  }
  if (code) root.appendChild(h("pre", {}, code.join("\n")));
  flush();
  return root;
}

function inline(text: string): Array<Node | string> {
  const out: Array<Node | string> = [];
  const pattern = /`([^`]+)`|\*\*([^*]+)\*\*|\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)/g;
  let at = 0;
  for (const match of text.matchAll(pattern)) {
    if (match.index > at) out.push(text.slice(at, match.index));
    if (match[1] !== undefined) out.push(h("code", {}, match[1]));
    else if (match[2] !== undefined) out.push(h("strong", {}, match[2]));
    else out.push(h("a", { href: match[4], target: "_blank", rel: "noopener noreferrer" }, match[3]));
    at = match.index + match[0].length;
  }
  if (at < text.length) out.push(text.slice(at));
  return out;
}
