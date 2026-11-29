// Control Panel → Update: this RAST, the latest release on GitHub and its
// notes, and one button that installs it (through the root terminal helper;
// RAST restarts on the way and this page follows along).

import { apiErrorMessage } from "../../core/api";
import { card } from "../../core/components";
import { h } from "../../core/dom";
import { formatDateTime, relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { getRealtime } from "../../core/realtime";
import type { UpdateView } from "../../core/types";
import { confirmDialog, copyText } from "../../core/ui";
import { pageIntro, type TabRenderContext } from "./common";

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

  const content = h("div", { class: "update-page" });
  host.append(pageIntro(null, "Install new versions of RAST. The database is backed up first, and RAST restarts for a moment."), content);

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
    blocks.push(statusCard(v));
    if (v.available && v.latest && !v.running) blocks.push(notesCard(v));
    if (!v.helper.on) {
      blocks.push(
        h(
          "div",
          { class: "update-note small muted" },
          iconSvg("terminal", 14),
          h("span", {}, "The root terminal helper is off, so updates install on the server: "),
          h("code", {}, v.command),
          h("button", { class: "btn btn-ghost btn-sm", type: "button", onClick: () => void copyText(v.command).then((done) => done && ctx.toast.success("Copied.")) }, "Copy"),
        ),
      );
    } else if (v.helper.version && v.helper.version !== v.current && !v.running) {
      blocks.push(
        h(
          "div",
          { class: "update-note small muted" },
          iconSvg("terminal", 14),
          h("span", {}, `The root terminal helper still runs RAST ${v.helper.version}.`),
          h("button", { class: "btn btn-ghost btn-sm", type: "button", onClick: () => void restartHelper() }, "Restart helper"),
        ),
      );
    }
    if (v.last && !v.running) blocks.push(lastCard(v.last));
    content.replaceChildren(...blocks.filter((b): b is HTMLElement => b !== null));
  }

  function statusCard(v: UpdateView): HTMLElement {
    let title: string;
    let detail: string;
    let tone = "ok";
    const buttons: HTMLElement[] = [];
    if (v.running) {
      tone = "busy";
      title = restarting ? `RAST is restarting on ${v.running.to}…` : `Installing RAST ${v.running.to}…`;
      detail = `Started by ${v.running.username} ${relativeTime(v.running.startedAt)}. This page follows along.`;
    } else if (v.available && v.latest) {
      tone = "new";
      title = `RAST ${v.latest.version} is available`;
      detail = `You have ${v.current}.${v.latest.publishedAt ? ` Released ${relativeTime(Date.parse(v.latest.publishedAt))}.` : ""}`;
      buttons.push(h("button", { class: "btn btn-primary", type: "button", disabled: !v.helper.on, onClick: () => void install() }, iconSvg("download", 15), h("span", {}, "Update now")));
    } else {
      title = "RAST is up to date";
      detail = `RAST ${v.current}.`;
    }
    const checked = v.checkedAt
      ? `Checked ${relativeTime(v.checkedAt)}${v.checkError ? " · that look failed" : ""}; RAST looks again every ${v.checkEveryHours} hours.`
      : `RAST looks for new versions every ${v.checkEveryHours} hours.`;
    if (!v.running) {
      const check = h("button", { class: "btn btn-ghost btn-sm", type: "button" }, iconSvg("refresh", 13), h("span", {}, "Check now"));
      check.addEventListener("click", () => {
        (check as HTMLButtonElement).disabled = true;
        void post("/api/system/update/check");
      });
      buttons.push(check);
    }
    return h(
      "section",
      { class: `update-status is-${tone}` },
      h("span", { class: "update-status-icon" }, v.running ? h("span", { class: "spinner" }) : iconSvg(tone === "new" ? "download" : "check", 22)),
      h(
        "div",
        { class: "update-status-text" },
        h("strong", {}, title),
        h("span", { class: "small muted" }, detail),
        h("span", { class: "small faint", title: v.checkError ?? "" }, checked),
      ),
      h("div", { class: "update-status-actions" }, ...buttons),
    );
  }

  function notesCard(v: UpdateView): HTMLElement {
    const latest = v.latest!;
    return card({
      title: `What's new in ${latest.version}`,
      actions: latest.url ? h("a", { class: "btn btn-ghost btn-sm", href: latest.url, target: "_blank", rel: "noopener noreferrer" }, "On GitHub") : undefined,
      children: [releaseNotes(latest.notes)],
      class: "update-notes",
    });
  }

  function lastCard(last: NonNullable<UpdateView["last"]>): HTMLElement {
    const line = last.ok
      ? `Updated from ${last.from} to ${last.to} by ${last.username}`
      : `Updating to ${last.to} failed: ${last.detail}`;
    const row = h(
      "div",
      { class: `update-last${last.ok ? "" : " is-failed"}` },
      iconSvg(last.ok ? "check" : "warning", 14),
      h("span", { class: "small", title: formatDateTime(last.finishedAt) }, `${line} · ${relativeTime(last.finishedAt)}`),
    );
    if (!last.output) return row;
    const details = h("details", { class: "update-output" }, h("summary", { class: "small muted" }, "Output"), h("pre", {}, last.output));
    return h("div", {}, row, details);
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
