// Mail: the account's own address and the shared ones it holds, in one
// window like Gmail — folders and mailboxes at the side, conversations in
// the middle, a compose panel at the bottom right.

import "./mail.css";

import type { AppContext } from "../../core/app";
import { apiErrorMessage } from "../../core/api";
import { debounce, h } from "../../core/dom";
import { formatBytes, formatClock, formatDateTime } from "../../core/format";
import { fileIcon, iconSvg } from "../../core/icons";
import { getRealtime } from "../../core/realtime";
import { confirmDialog, contextMenu } from "../../core/ui";
import { answer, compose, type ComposeHost } from "./compose";
import type { Folder, MailAddress, MailMessage, MailOverview, MailPlace, MailThread, ThreadPage, ThreadSummary } from "./types";

const FOLDERS: Array<{ id: Folder; label: string; icon: string }> = [
  { id: "inbox", label: "Inbox", icon: "inbox" },
  { id: "starred", label: "Starred", icon: "star" },
  { id: "sent", label: "Sent", icon: "send" },
  { id: "drafts", label: "Drafts", icon: "file" },
  { id: "all", label: "All mail", icon: "mail" },
  { id: "spam", label: "Spam", icon: "spam" },
  { id: "trash", label: "Trash", icon: "trash" },
];

/** What an action that moves conversations says, with Undo beside it. */
const MOVED: Record<string, string> = { archive: "archived", trash: "moved to Trash", spam: "moved to Spam", notspam: "moved to Inbox", restore: "moved to Inbox" };

/** Where a message's folder is shown. */
function viewOf(folder: string): Folder {
  if (folder === "archive") return "all";
  return (FOLDERS.find((f) => f.id === folder)?.id ?? "all") as Folder;
}

function shortDate(ts: number): string {
  const date = new Date(ts);
  const now = new Date();
  if (date.toDateString() === now.toDateString()) return formatClock(ts);
  if (date.getFullYear() === now.getFullYear()) return date.toLocaleDateString(undefined, { month: "short", day: "numeric" });
  return date.toLocaleDateString(undefined, { year: "numeric", month: "short", day: "numeric" });
}

function initials(name: string): string {
  const clean = name.replace(/<.*>/, "").trim() || "?";
  return clean.slice(0, 1).toUpperCase();
}

/** A stable colour for a sender's circle. */
function hue(text: string): number {
  let hash = 0;
  for (const c of text.toLowerCase()) hash = (hash * 31 + c.charCodeAt(0)) >>> 0;
  return hash % 360;
}

/** Plain text with its web addresses as links. */
function linkified(text: string): Node[] {
  const out: Node[] = [];
  const pattern = /\bhttps?:\/\/[^\s<>"')\]]+/g;
  let at = 0;
  for (const match of text.matchAll(pattern)) {
    if (match.index > at) out.push(document.createTextNode(text.slice(at, match.index)));
    out.push(h("a", { href: match[0], target: "_blank", rel: "noopener noreferrer" }, match[0]));
    at = match.index + match[0].length;
  }
  if (at < text.length) out.push(document.createTextNode(text.slice(at)));
  return out;
}

function parsePlace(params: unknown): Partial<MailPlace> & { message?: number } {
  if (!params || typeof params !== "object") return {};
  const p = params as Record<string, unknown>;
  const out: Partial<MailPlace> & { message?: number } = {};
  if (p.box === "all" || typeof p.box === "number") out.box = p.box;
  if (typeof p.folder === "string" && FOLDERS.some((f) => f.id === p.folder)) out.folder = p.folder as Folder;
  if (typeof p.q === "string") out.q = p.q;
  if (typeof p.page === "number") out.page = p.page;
  if (typeof p.thread === "number" || p.thread === null) out.thread = p.thread as number | null;
  if (typeof p.message === "number") out.message = p.message;
  return out;
}

/** Show the mailbox in the window; it loads while the window is already there. */
export function openMail(ctx: AppContext): void {
  void mountMail(ctx).catch((error) => console.error("Mail failed to start", error));
}

async function mountMail(ctx: AppContext): Promise<void> {
  ctx.setTitle("Mail");
  const root = h("div", { class: "mail-app" });
  ctx.root.replaceChildren(root);

  let overview: MailOverview | null = null;
  const place: MailPlace = { box: "all", folder: "inbox", q: "", page: 0, thread: null };
  let page: ThreadPage | null = null;
  let thread: MailThread | null = null;
  const selected = new Set<number>();
  let disposed = false;

  const host: ComposeHost = {
    ctx,
    root,
    addresses: () => overview?.addresses ?? [],
    maxMessage: () => overview?.maxMessage ?? 25 * 1024 * 1024,
    changed: () => refreshSoon(),
  };

  // ---- Layout -------------------------------------------------------------
  const side = h("aside", { class: "mail-side" });
  const search = h("input", {
    class: "mail-search-input",
    type: "search",
    placeholder: "Search mail",
    spellcheck: false,
    onKeyDown: (e) => {
      if (e.key === "Enter") go({ q: search.value.trim(), folder: search.value.trim() ? "all" : place.folder, page: 0, thread: null });
      if (e.key === "Escape" && search.value) {
        search.value = "";
        go({ q: "", page: 0, thread: null });
      }
    },
  }) as HTMLInputElement;
  const top = h(
    "header",
    { class: "mail-top" },
    h("label", { class: "mail-search" }, iconSvg("search", 16), search,
      h("button", { class: "mail-icon-btn mail-search-clear", type: "button", title: "Clear search", onClick: () => { search.value = ""; go({ q: "", page: 0, thread: null }); } }, iconSvg("close", 13))),
  );
  const view = h("div", { class: "mail-view" });
  const main = h("section", { class: "mail-main" }, top, view);
  root.append(side, main);

  // ---- Data ---------------------------------------------------------------
  async function loadOverview(): Promise<void> {
    overview = await ctx.api.get<MailOverview>("/api/mail");
    if (place.box !== "all" && !overview.addresses.some((a) => a.id === place.box)) place.box = "all";
    renderSide();
  }

  async function loadList(): Promise<void> {
    page = await ctx.api.get<ThreadPage>("/api/mail/threads", { box: String(place.box), folder: place.folder, q: place.q || undefined, page: place.page });
    for (const id of [...selected]) if (!page.threads.some((t) => t.threadId === id)) selected.delete(id);
  }

  async function loadThread(): Promise<void> {
    if (place.thread === null) return;
    thread = await ctx.api.get<MailThread>(`/api/mail/threads/${place.thread}`, { folder: place.folder });
  }

  async function render(): Promise<void> {
    if (disposed) return;
    if (!overview?.domain) {
      view.replaceChildren(noDomain());
      return;
    }
    try {
      if (place.thread !== null) {
        await loadThread();
        renderThread();
      } else {
        await loadList();
        renderList();
      }
    } catch (error) {
      if (place.thread !== null) {
        place.thread = null;
        thread = null;
        void render();
        return;
      }
      view.replaceChildren(h("div", { class: "error-state" }, h("div", { class: "error-title" }, "Mail could not load"), h("div", { class: "error-detail" }, apiErrorMessage(error))));
    }
  }

  function go(next: Partial<MailPlace>): void {
    Object.assign(place, next);
    if (next.folder !== undefined || next.box !== undefined || next.q !== undefined) selected.clear();
    if (place.thread === null) thread = null;
    search.value = place.q;
    ctx.saveState({ ...place });
    renderSide();
    void render();
  }

  let refreshing = false;
  let refreshQueued = false;

  async function runRefresh(): Promise<void> {
    if (disposed) return;
    if (refreshing) {
      refreshQueued = true;
      return;
    }
    refreshing = true;
    try {
      do {
        refreshQueued = false;
        const hadDomain = Boolean(overview?.domain);
        await loadOverview();
        if (disposed) return;
        if (!overview?.domain || !hadDomain) {
          // The domain was just set (or removed): the whole view changes.
          await render();
          continue;
        }
        if (place.thread !== null) {
          const before = threadKey(thread);
          await loadThread();
          if (!disposed && threadKey(thread) !== before) renderThread();
        } else {
          await loadList();
          if (!disposed) renderList();
        }
      } while (refreshQueued && !disposed);
    } catch {
      // The next change tries again.
    } finally {
      refreshing = false;
    }
  }

  const refreshSoon = debounce(() => {
    void runRefresh();
  }, 200);

  function threadKey(t: MailThread | null): string {
    return t ? t.messages.map((m) => `${m.id}:${m.status}:${m.starred}:${m.seen}:${m.folder}`).join(",") : "";
  }

  // ---- Side bar -----------------------------------------------------------
  function counts(): { inbox: number; spam: number; drafts: number } {
    const boxes = (overview?.addresses ?? []).filter((a) => place.box === "all" || a.id === place.box);
    return {
      inbox: boxes.reduce((n, a) => n + (a.counts.inbox ?? 0), 0),
      spam: boxes.reduce((n, a) => n + (a.counts.spam ?? 0), 0),
      drafts: boxes.reduce((n, a) => n + (a.counts.drafts ?? 0), 0),
    };
  }

  function renderSide(): void {
    const n = counts();
    const shown: Partial<Record<Folder, number>> = { inbox: n.inbox, spam: n.spam, drafts: n.drafts };
    const addresses = overview?.addresses ?? [];
    const boxes = addresses.length > 1
      ? h(
          "nav",
          { class: "mail-boxes" },
          h("div", { class: "mail-boxes-title" }, "Mailboxes"),
          boxButton("all", "All mailboxes", "mail", addresses.reduce((s, a) => s + (a.counts.inbox ?? 0), 0)),
          ...addresses.map((a) => boxButton(a.id, a.address, a.kind === "shared" ? "users" : "user", a.counts.inbox ?? 0, a.name)),
        )
      : "";
    side.replaceChildren(
      h("button", { class: "mail-compose-btn", type: "button", title: "Write a message", ariaLabel: "Compose", disabled: !addresses.length, onClick: () => void compose(host, { from: place.box === "all" ? undefined : place.box }) }, iconSvg("compose", 18), h("span", {}, "Compose")),
      h(
        "nav",
        { class: "mail-folders" },
        ...FOLDERS.map((folder) =>
          h(
            "button",
            {
              class: `mail-nav${place.folder === folder.id && !place.q ? " is-active" : ""}${(shown[folder.id] ?? 0) > 0 && folder.id !== "drafts" ? " has-unread" : ""}`,
              type: "button",
              title: folder.label,
              ariaLabel: `${folder.label}${(shown[folder.id] ?? 0) > 0 ? `, ${shown[folder.id]}` : ""}`,
              onClick: () => go({ folder: folder.id, page: 0, thread: null, q: "" }),
            },
            iconSvg(folder.icon, 17),
            h("span", { class: "mail-nav-label" }, folder.label),
            (shown[folder.id] ?? 0) > 0 ? h("span", { class: "mail-nav-count" }, String(shown[folder.id])) : null,
          ),
        ),
      ),
      boxes,
    );
  }

  function boxButton(id: "all" | number, label: string, icon: string, unread: number, title?: string): HTMLElement {
    return h(
      "button",
      { class: `mail-nav${place.box === id ? " is-active" : ""}${unread ? " has-unread" : ""}`, type: "button", title: title || label, ariaLabel: `${label}${unread ? `, ${unread} unread` : ""}`, onClick: () => go({ box: id, page: 0, thread: null }) },
      iconSvg(icon, 16),
      h("span", { class: "mail-nav-label" }, label),
      unread ? h("span", { class: "mail-nav-count" }, String(unread)) : null,
    );
  }

  function noDomain(): HTMLElement {
    const admin = ctx.store.get().user?.role === "admin";
    return h(
      "div",
      { class: "mail-empty" },
      iconSvg("mail", 40),
      h("strong", {}, "Mail is ready to set up"),
      h("span", { class: "muted" }, admin ? "Choose the domain in Control Panel → Mail: every account then gets its own address." : "An administrator chooses the domain in Control Panel → Mail; your address appears here then."),
      admin ? h("button", { class: "btn btn-primary", type: "button", onClick: () => ctx.openApp("controlpanel", { tab: "mail" }) }, "Open Control Panel") : null,
    );
  }

  // ---- Conversation list --------------------------------------------------
  async function act(action: string, threadIds: number[], ids: number[] = []): Promise<void> {
    if (!threadIds.length && !ids.length) return;
    try {
      const { before } = await ctx.api.post<{ before?: Record<string, number[]> }>("/api/mail/messages/action", { threadIds, ids, folder: place.folder, action });
      selected.clear();
      const done = MOVED[action];
      const count = threadIds.length || ids.length;
      if (done && before) ctx.toast.info(count > 1 ? `${count} ${threadIds.length ? "conversations" : "messages"} ${done}` : `${threadIds.length ? "Conversation" : "Message"} ${done}`, { action: { label: "Undo", onClick: () => void takeBack(before) } });
      if (["archive", "trash", "spam", "notspam", "delete", "inbox"].includes(action) && place.thread !== null) {
        go({ thread: null });
      } else {
        refreshSoon();
      }
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  /** Put messages back in the folders they were in. */
  async function takeBack(before: Record<string, number[]>): Promise<void> {
    try {
      for (const [folder, ids] of Object.entries(before)) {
        const steps = folder === "trash" ? ["trash"] : folder === "archive" || folder === "spam" ? ["restore", folder] : ["restore"];
        for (const action of steps) await ctx.api.post("/api/mail/messages/action", { ids, action });
      }
      refreshSoon();
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  function toolbarButton(icon: string, label: string, onClick: () => void, extra = ""): HTMLElement {
    return h("button", { class: `mail-icon-btn ${extra}`, type: "button", title: label, ariaLabel: label, onClick }, iconSvg(icon, 17));
  }

  function selectionActions(ids: number[], inThread = false): HTMLElement[] {
    const inTrash = place.folder === "trash";
    const inSpam = place.folder === "spam";
    const out: HTMLElement[] = [];
    if (!inTrash && !inSpam && place.folder !== "sent" && place.folder !== "drafts") out.push(toolbarButton("archive", "Archive", () => void act("archive", ids)));
    if (inSpam) out.push(toolbarButton("inbox", "Not spam", () => void act("notspam", ids)));
    else if (!inTrash && place.folder !== "sent" && place.folder !== "drafts") out.push(toolbarButton("spam", "Report spam", () => void act("spam", ids)));
    if (inTrash || inSpam) {
      out.push(toolbarButton("restore", "Move to Inbox", () => void act("restore", ids)));
      out.push(toolbarButton("trash", "Delete forever", () => void deleteForever(ids), "is-danger"));
    } else {
      out.push(toolbarButton("trash", "Delete", () => void act("trash", ids)));
    }
    if (!inThread) out.push(toolbarButton("mail", "Mark as read", () => void act("read", ids)));
    out.push(toolbarButton("mail-unread", "Mark as unread", () => void act("unread", ids)));
    return out;
  }

  async function deleteForever(ids: number[]): Promise<void> {
    const ok = await confirmDialog({
      title: "Delete forever",
      message: `${ids.length === 1 ? "This conversation is" : `These ${ids.length} conversations are`} deleted for good, with their attachments.`,
      confirmLabel: "Delete forever",
      danger: true,
      within: root,
    });
    if (ok) await act("delete", ids);
  }

  function renderList(): void {
    if (!page) return;
    const p = page;
    const allIds = p.threads.map((t) => t.threadId);
    const ids = [...selected];
    const check = h("input", { type: "checkbox", class: "mail-check", title: "Select all", ariaLabel: "Select all", checked: ids.length > 0 && ids.length === allIds.length }) as HTMLInputElement;
    check.indeterminate = ids.length > 0 && ids.length < allIds.length;
    check.addEventListener("change", () => {
      if (check.checked) allIds.forEach((id) => selected.add(id));
      else selected.clear();
      renderList();
    });
    const from = p.total ? p.page * p.pageSize + 1 : 0;
    const to = Math.min(p.total, (p.page + 1) * p.pageSize);
    const toolbar = h(
      "div",
      { class: "mail-toolbar" },
      check,
      ...(ids.length ? selectionActions(ids) : []),
      place.folder === "trash" || place.folder === "spam"
        ? h("button", { class: "btn btn-ghost btn-sm", type: "button", disabled: !p.total, onClick: () => void emptyFolder() }, place.folder === "trash" ? "Empty Trash" : "Delete all spam")
        : null,
      h("span", { class: "mail-spacer" }),
      h("span", { class: "small muted" }, p.total ? `${from}–${to} of ${p.total}` : ""),
      toolbarButton("chevron-left", "Newer", () => go({ page: Math.max(0, place.page - 1) }), place.page === 0 ? "is-off" : ""),
      toolbarButton("chevron-right", "Older", () => go({ page: place.page + 1 }), to >= p.total ? "is-off" : ""),
    );
    const heading = place.q ? h("div", { class: "mail-search-note small muted" }, `Results for “${place.q}”`) : null;
    if (!p.threads.length) {
      const empty: Record<string, string> = {
        inbox: "Your inbox is empty.",
        starred: "Star messages to find them here.",
        sent: "Mail you send shows up here.",
        drafts: "Unsent messages are kept here.",
        all: place.q ? "No mail matches your search." : "No mail yet.",
        spam: "No spam here.",
        trash: "Trash is empty.",
      };
      view.replaceChildren(toolbar, heading ?? "", h("div", { class: "mail-empty" }, iconSvg(FOLDERS.find((f) => f.id === place.folder)?.icon ?? "mail", 36), h("span", { class: "muted" }, empty[place.folder] ?? "No mail.")));
      return;
    }
    // The same page drawn anew (new mail, a star): it stays where it was read.
    const old = view.querySelector<HTMLElement>(".mail-list");
    const key = `${place.box}|${place.folder}|${place.q}|${p.page}`;
    const top = old?.dataset.key === key ? old.scrollTop : 0;
    const focused = old?.contains(document.activeElement) ? (document.activeElement as HTMLElement).closest<HTMLElement>(".mail-row") : null;
    const part = focused && document.activeElement !== focused ? [...focused.children].indexOf(document.activeElement as Element) : -1;
    const list = h("div", { class: "mail-list", role: "list", dataset: { key } }, ...p.threads.map(row));
    view.replaceChildren(toolbar, heading ?? "", list);
    list.scrollTop = top;
    const again = focused ? list.querySelector<HTMLElement>(`[data-thread="${focused.dataset.thread}"]`) : null;
    if (again) ((again.children[part] as HTMLElement | undefined) ?? again).focus({ preventScroll: true });
  }

  async function emptyFolder(): Promise<void> {
    const trash = place.folder === "trash";
    const ok = await confirmDialog({
      title: trash ? "Empty Trash" : "Delete all spam",
      message: `Every message in ${trash ? "Trash" : "Spam"}${place.box === "all" ? "" : " of this mailbox"} is deleted for good.`,
      confirmLabel: "Delete forever",
      danger: true,
      within: root,
    });
    if (!ok) return;
    try {
      await ctx.api.post("/api/mail/trash/empty", { box: String(place.box), folder: place.folder });
      refreshSoon();
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  function addressLabel(id: number): string {
    return overview?.addresses.find((a) => a.id === id)?.address ?? "";
  }

  function row(t: ThreadSummary): HTMLElement {
    const names = t.participants.slice(-3);
    const who = h(
      "span",
      { class: "mail-row-who" },
      ...names.flatMap((p, i) => [
        i ? ", " : "",
        h("span", { class: p.draft ? "mail-draft-label" : p.unread ? "is-unread" : "" }, p.name),
      ]),
      t.count > 1 ? h("span", { class: "mail-row-count" }, String(t.count)) : "",
    );
    const box = place.box === "all" && (overview?.addresses.length ?? 0) > 1 ? h("span", { class: "mail-row-box" }, addressLabel(t.addressId).split("@")[0] ?? "") : null;
    const star = h(
      "button",
      { class: `mail-star${t.starred ? " is-on" : ""}`, type: "button", title: t.starred ? "Remove star" : "Add star", ariaLabel: "Star", ariaPressed: t.starred, onClick: (e) => { e.stopPropagation(); void act(t.starred ? "unstar" : "star", [t.threadId]); } },
      iconSvg(t.starred ? "star-filled" : "star", 16),
    );
    const check = h("input", { type: "checkbox", class: "mail-check", ariaLabel: `Select: ${t.subject || "(no subject)"}`, checked: selected.has(t.threadId), onClick: (e) => e.stopPropagation() }) as HTMLInputElement;
    check.addEventListener("change", () => {
      if (check.checked) selected.add(t.threadId);
      else selected.delete(t.threadId);
      renderList();
    });
    const el = h(
      "div",
      {
        class: `mail-row${t.unread ? " is-unread" : ""}${selected.has(t.threadId) ? " is-selected" : ""}`,
        role: "listitem",
        tabIndex: 0,
        dataset: { thread: String(t.threadId) },
        onClick: () => openThread(t),
        onKeyDown: (e) => { if (e.key === "Enter") openThread(t); },
        onContextMenu: (e) => {
          e.preventDefault();
          const ids = selected.has(t.threadId) ? [...selected] : [t.threadId];
          contextMenu(e.clientX, e.clientY, [
            { label: "Open", icon: "external", onClick: () => openThread(t) },
            { label: t.unread ? "Mark as read" : "Mark as unread", icon: "mail", onClick: () => void act(t.unread ? "read" : "unread", ids) },
            { label: t.starred ? "Remove star" : "Add star", icon: "star", onClick: () => void act(t.starred ? "unstar" : "star", ids) },
            "separator",
            ...(place.folder === "trash" || place.folder === "spam"
              ? [{ label: "Move to Inbox", icon: "restore", onClick: () => void act("restore", ids) }, { label: "Delete forever", icon: "trash", danger: true, onClick: () => void deleteForever(ids) }]
              : [{ label: "Archive", icon: "archive", onClick: () => void act("archive", ids) }, { label: "Delete", icon: "trash", onClick: () => void act("trash", ids) }]),
          ]);
        },
      },
      check,
      star,
      who,
      h(
        "span",
        { class: "mail-row-text" },
        box,
        t.failed ? h("span", { class: "mail-row-failed" }, "Not sent") : null,
        h("span", { class: "mail-row-subject" }, t.subject || "(no subject)"),
        t.snippet ? h("span", { class: "mail-row-snippet" }, ` — ${t.snippet}`) : null,
      ),
      t.hasAttachments ? h("span", { class: "mail-row-attach", title: "Has attachments" }, iconSvg("attach", 14)) : null,
      h("time", { class: "mail-row-date", title: formatDateTime(t.date) }, shortDate(t.date)),
    );
    return el;
  }

  function openThread(t: ThreadSummary): void {
    // A draft on its own opens in the compose panel.
    if (place.folder === "drafts" && t.count === 0) {
      void (async () => {
        try {
          const full = await ctx.api.get<MailThread>(`/api/mail/threads/${t.threadId}`, { folder: "drafts" });
          const draft = full.messages.find((m) => m.folder === "drafts");
          if (draft) void editDraft(draft);
        } catch (error) {
          ctx.toast.error(apiErrorMessage(error));
        }
      })();
      return;
    }
    go({ thread: t.threadId });
  }

  async function editDraft(message: MailMessage): Promise<void> {
    const draft = message.draft;
    await compose(host, { ...(draft ?? {}), from: message.addressId, draftId: message.id });
  }

  // ---- Conversation -------------------------------------------------------
  function renderThread(): void {
    if (!thread) return;
    const t = thread;
    const real = t.messages.filter((m) => m.folder !== "drafts");
    const ids = [t.threadId];
    const last = real[real.length - 1] ?? t.messages[t.messages.length - 1];
    const toolbar = h(
      "div",
      { class: "mail-toolbar" },
      toolbarButton("arrow-left", "Back", () => go({ thread: null })),
      ...selectionActions(ids, true),
      h("span", { class: "mail-spacer" }),
    );
    const folders = [...new Set(t.messages.map((m) => m.folder))].filter((f) => f !== "drafts");
    const head = h(
      "div",
      { class: "mail-thread-head" },
      h("h2", { class: "mail-thread-subject" }, t.subject || "(no subject)"),
      ...folders.map((f) => h("span", { class: "mail-folder-chip" }, f === "archive" ? "Archived" : (FOLDERS.find((x) => x.id === f)?.label ?? f))),
      (overview?.addresses.length ?? 0) > 1 ? h("span", { class: "mail-folder-chip is-box" }, addressLabel(t.addressId)) : null,
    );
    const items = t.messages.map((m, i) => messageView(m, i === t.messages.length - 1 || !m.seen || m === last));
    const foot = last && last.folder !== "drafts"
      ? h(
          "div",
          { class: "mail-thread-foot" },
          h("button", { class: "btn", type: "button", onClick: () => void compose(host, answer(last, "reply", host.addresses())) }, iconSvg("reply", 15), h("span", {}, "Reply")),
          last.to.length + last.cc.length > 1
            ? h("button", { class: "btn", type: "button", onClick: () => void compose(host, answer(last, "all", host.addresses())) }, iconSvg("reply-all", 15), h("span", {}, "Reply all"))
            : null,
          h("button", { class: "btn", type: "button", onClick: () => void compose(host, answer(last, "forward", host.addresses())) }, iconSvg("forward", 15), h("span", {}, "Forward")),
        )
      : null;
    const scroller = h("div", { class: "mail-thread" }, head, ...items, foot ?? "");
    view.replaceChildren(toolbar, scroller);
  }

  function recipients(m: MailMessage): string {
    const mine = new Set(host.addresses().map((a) => a.address.toLowerCase()));
    const names = [...m.to, ...m.cc].map((p) => (mine.has(p.address.toLowerCase()) && m.direction === "in" ? "me" : p.name || p.address));
    const bcc = m.bcc.length ? `, bcc: ${m.bcc.map((p) => p.name || p.address).join(", ")}` : "";
    return `to ${names.join(", ") || "(nobody)"}${bcc}`;
  }

  function messageView(m: MailMessage, open: boolean): HTMLElement {
    const isDraft = m.folder === "drafts";
    const sender = isDraft ? "Draft" : m.direction === "out" && m.sentBy?.me ? "me" : m.from.name || m.from.address;
    const article = h("article", { class: `mail-msg${open ? " is-open" : ""}${isDraft ? " is-draft" : ""}` });
    const avatar = h("span", { class: "mail-avatar", style: `--h:${hue(m.from.address)}` }, initials(m.from.name || m.from.address));
    const star = h(
      "button",
      { class: `mail-star${m.starred ? " is-on" : ""}`, type: "button", title: m.starred ? "Remove star" : "Add star", ariaLabel: "Star", ariaPressed: m.starred, onClick: (e) => { e.stopPropagation(); void act(m.starred ? "unstar" : "star", [], [m.id]); } },
      iconSvg(m.starred ? "star-filled" : "star", 16),
    );
    const more = h("button", { class: "mail-icon-btn", type: "button", title: "More", onClick: (e) => {
      e.stopPropagation();
      const rect = (e.currentTarget as HTMLElement).getBoundingClientRect();
      contextMenu(rect.left, rect.bottom, [
        { label: "Reply", icon: "reply", onClick: () => void compose(host, answer(m, "reply", host.addresses())) },
        { label: "Reply all", icon: "reply-all", onClick: () => void compose(host, answer(m, "all", host.addresses())) },
        { label: "Forward", icon: "forward", onClick: () => void compose(host, answer(m, "forward", host.addresses())) },
        "separator",
        { label: m.seen ? "Mark as unread" : "Mark as read", icon: "mail", onClick: () => void act(m.seen ? "unread" : "read", [], [m.id]) },
        { label: "Download message", icon: "download", onClick: () => window.open(`/api/mail/messages/${m.id}/raw`, "_blank", "noopener") },
        { label: "Delete this message", icon: "trash", onClick: () => void act("trash", [], [m.id]) },
      ]);
    } }, iconSvg("more", 16));
    const header = h(
      "header",
      { class: "mail-msg-head", onClick: () => { if (!isDraft) { article.classList.toggle("is-open"); fill(); } } },
      avatar,
      h(
        "div",
        { class: "mail-msg-who" },
        h("div", {}, h("strong", { class: isDraft ? "mail-draft-label" : "" }, sender), isDraft ? "" : h("span", { class: "mail-msg-address faint" }, ` <${m.from.address}>`)),
        h("div", { class: "mail-msg-to small muted" }, recipients(m)),
        h("div", { class: "mail-msg-snippet small muted" }, m.snippet),
      ),
      h("span", { class: "mail-msg-meta" },
        m.attachments.length ? iconSvg("attach", 14) : "",
        h("time", { class: "small muted", title: formatDateTime(m.date) }, shortDate(m.date)),
        isDraft ? "" : star,
        isDraft ? "" : h("button", { class: "mail-icon-btn", type: "button", title: "Reply", onClick: (e) => { e.stopPropagation(); void compose(host, answer(m, "reply", host.addresses())); } }, iconSvg("reply", 16)),
        isDraft ? "" : more,
      ),
    );
    const body = h("div", { class: "mail-msg-body" });
    article.append(header, body);
    let filled = false;
    function fill(): void {
      if (filled || !article.classList.contains("is-open")) return;
      filled = true;
      const parts: Node[] = [];
      if (m.direction === "out" && m.status === "sending") parts.push(h("div", { class: "mail-status is-busy small" }, h("span", { class: "spinner" }), m.statusDetail ? `Sending… ${m.statusDetail}` : "Sending…"));
      if (m.status === "failed")
        parts.push(
          h("div", { class: "mail-status is-failed small" }, iconSvg("warning", 14), h("span", {}, `Not sent: ${m.statusDetail}`),
            h("button", { class: "btn btn-sm", type: "button", onClick: () => void retry(m.id) }, "Send again")),
        );
      if (m.auth === "fail") parts.push(h("div", { class: "mail-status is-warn small" }, iconSvg("spam", 14), "This message did not pass the sender's domain check. Be careful with its links."));
      if (isDraft) {
        parts.push(h("div", { class: "mail-text" }, ...linkified(m.text)));
        parts.push(h("div", { class: "mail-msg-actions" }, h("button", { class: "btn btn-sm", type: "button", onClick: () => void editDraft(m) }, iconSvg("edit", 14), h("span", {}, "Edit draft"))));
      } else if (m.hasHtml) {
        parts.push(htmlBody(m));
      } else {
        parts.push(h("div", { class: "mail-text" }, ...linkified(m.text)));
        if (m.clipped) parts.push(h("a", { class: "small", href: `/api/mail/messages/${m.id}/raw`, target: "_blank", rel: "noopener" }, "Message clipped — download the whole message"));
      }
      if (m.attachments.length) {
        parts.push(
          h(
            "div",
            { class: "mail-attachments" },
            ...m.attachments.map((a) =>
              h("a", { class: "mail-attachment", href: `/api/mail/messages/${m.id}/attachments/${a.index}`, download: a.name, title: `Download ${a.name}` },
                iconSvg(fileIcon({ kind: "file", name: a.name, mime: a.type }), 22),
                h("span", { class: "mail-attachment-name" }, a.name),
                h("span", { class: "small faint" }, formatBytes(a.size))),
            ),
          ),
        );
      }
      body.replaceChildren(...parts);
    }
    fill();
    return article;
  }

  const frameThemeSyncs = new Set<() => void>();

  function cssColorRgb(value: string): [number, number, number, number] | null {
    const match = /^rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)(?:\s*,\s*([\d.]+))?\s*\)$/i.exec(value.trim());
    if (!match) return null;
    return [Number(match[1]), Number(match[2]), Number(match[3]), match[4] === undefined ? 1 : Number(match[4])];
  }

  function hasExplicitLightPageCanvas(doc: Document): boolean {
    const body = doc.body;
    if (!body) return false;
    const isLight = (value: string | null | undefined): boolean => {
      if (!value) return false;
      const rgba = cssColorRgb(value);
      if (!rgba || rgba[3] < 0.2) return false;
      const lum = (0.299 * rgba[0] + 0.587 * rgba[1] + 0.114 * rgba[2]) / 255;
      return lum > 0.72;
    };
    // Check whether the email author set an explicit light background on body or its main table/wrapper.
    if (body.hasAttribute("bgcolor") || body.style.backgroundColor || body.style.background) {
      const bg = doc.defaultView?.getComputedStyle(body).backgroundColor;
      if (isLight(bg)) return true;
    }
    const directBlocks = Array.from(body.children).filter((el): el is HTMLElement => el instanceof HTMLElement);
    // Single centered/table newsletter container with its own white canvas (e.g. verification emails).
    if (directBlocks.length <= 2) {
      for (const el of directBlocks) {
        const candidate = el.tagName === "CENTER" ? (el.firstElementChild as HTMLElement | null) : el;
        if (!candidate) continue;
        if (candidate.tagName === "TABLE" || candidate.getAttribute("role") === "presentation") {
          const bg = doc.defaultView?.getComputedStyle(candidate).backgroundColor;
          if (isLight(bg)) return true;
        }
      }
    }
    return false;
  }

  function hasExplicitDarkPageCanvas(doc: Document): boolean {
    const body = doc.body;
    if (!body) return false;
    const isDark = (value: string | null | undefined): boolean => {
      if (!value) return false;
      const rgba = cssColorRgb(value);
      if (!rgba || rgba[3] < 0.2) return false;
      const lum = (0.299 * rgba[0] + 0.587 * rgba[1] + 0.114 * rgba[2]) / 255;
      return lum < 0.3;
    };
    const bg = doc.defaultView?.getComputedStyle(body).backgroundColor;
    if (body.hasAttribute("bgcolor") || body.style.backgroundColor || body.style.background) {
      if (isDark(bg)) return true;
    }
    const first = body.firstElementChild as HTMLElement | null;
    if (first && isDark(doc.defaultView?.getComputedStyle(first).backgroundColor)) return true;
    return false;
  }

  function applyFrameTheme(frame: HTMLIFrameElement, wrap: HTMLElement): void {
    try {
      const doc = frame.contentDocument;
      if (!doc?.head || !doc.body) return;
      const rootStyle = getComputedStyle(document.documentElement);
      const isDark = document.documentElement.getAttribute("data-theme") === "dark";
      const text = rootStyle.getPropertyValue("--text").trim() || (isDark ? "#e8edf3" : "#26323f");
      const textDim = rootStyle.getPropertyValue("--text-dim").trim() || (isDark ? "#b3bdc9" : "#4e5a67");
      const accent = rootStyle.getPropertyValue("--accent").trim() || (isDark ? "#7cb3f4" : "#2563eb");
      const border = rootStyle.getPropertyValue("--border-strong").trim() || (isDark ? "#4a5563" : "#c7cfd8");

      let styleEl = doc.getElementById("rast-mail-theme") as HTMLStyleElement | null;
      if (!styleEl) {
        styleEl = doc.createElement("style");
        styleEl.id = "rast-mail-theme";
        doc.head.appendChild(styleEl);
      }

      // Reset our override first so canvas detection reads the email's own styling.
      styleEl.textContent = "html{background:transparent!important}body{background:transparent}";
      const lightCanvas = hasExplicitLightPageCanvas(doc);
      const darkCanvas = hasExplicitDarkPageCanvas(doc);

      wrap.classList.toggle("is-light-canvas", isDark && lightCanvas && !darkCanvas);

      if (isDark && lightCanvas && !darkCanvas) {
        // Newsletter/transactional email explicitly authored on a white canvas:
        // preserve its light canvas cleanly inside a rounded card so logos & dark text stay crisp.
        styleEl.textContent = `
          html { background: #ffffff !important; color: #202124 !important; color-scheme: light; }
          body { margin: 0; padding: 14px 16px !important; background: #ffffff; color: #202124; }
        `;
      } else if (isDark) {
        // Plain/reply HTML or dark-themed HTML: blend into RAST's dark surface with no white frame.
        styleEl.textContent = `
          html { background: transparent !important; color: ${text} !important; color-scheme: dark; }
          body { margin: 0; padding: ${darkCanvas ? "0" : "2px 0 6px"} !important; background: transparent; color: ${text}; }
          a { color: ${accent}; }
          blockquote, .gmail_quote blockquote, .rast-quote blockquote {
            border-left: 2px solid ${border} !important;
            color: ${textDim};
          }
          .gmail_attr, .rast-quote { color: ${textDim}; }
          hr { border: 0; border-top: 1px solid ${border}; }
        `;
      } else {
        styleEl.textContent = `
          html { background: transparent !important; color: ${text} !important; color-scheme: light; }
          body { margin: 0; padding: ${darkCanvas ? "0" : "2px 0 6px"} !important; background: transparent; color: ${text}; }
          a { color: ${accent}; }
          blockquote, .gmail_quote blockquote, .rast-quote blockquote {
            border-left: 2px solid ${border} !important;
            color: ${textDim};
          }
          .gmail_attr, .rast-quote { color: ${textDim}; }
        `;
      }
    } catch {
      // Sandboxed/other-origin fallback: keep default rendering.
    }
  }

  function htmlBody(m: MailMessage): HTMLElement {
    const wrap = h("div", { class: "mail-html" });
    const frame = h("iframe", { class: "mail-frame", title: "Message" }) as HTMLIFrameElement;
    frame.setAttribute("sandbox", "allow-same-origin allow-popups allow-popups-to-escape-sandbox");
    frame.setAttribute("referrerpolicy", "no-referrer");
    let observer: ResizeObserver | null = null;
    const fit = (): void => {
      try {
        const doc = frame.contentDocument;
        if (!doc?.documentElement) return;
        const bodyH = doc.body ? doc.body.scrollHeight : 0;
        const docH = doc.documentElement.scrollHeight;
        const next = Math.max(bodyH, docH, 40);
        frame.style.height = `${Math.min(20000, next + 4)}px`;
      } catch {
        // Another origin: the frame keeps its height.
      }
    };
    const syncTheme = (): void => {
      if (!frame.isConnected) {
        frameThemeSyncs.delete(syncTheme);
        observer?.disconnect();
        observer = null;
        return;
      }
      applyFrameTheme(frame, wrap);
      fit();
    };
    frameThemeSyncs.add(syncTheme);
    frame.addEventListener("load", () => {
      applyFrameTheme(frame, wrap);
      fit();
      const doc = frame.contentDocument;
      observer?.disconnect();
      if (doc?.body) {
        observer = new ResizeObserver(fit);
        observer.observe(doc.body);
        for (const img of Array.from(doc.images)) {
          if (!img.complete) img.addEventListener("load", fit, { once: true });
        }
      }
    });
    const load = (images: boolean): void => {
      frame.src = `/api/mail/messages/${m.id}/html${images ? "?images=1" : ""}`;
    };
    wrap.appendChild(frame);
    void (async () => {
      try {
        const response = await fetch(`/api/mail/messages/${m.id}/html`, { credentials: "same-origin" });
        if (response.headers.get("x-rast-remote-images") === "1") {
          const banner = h("div", { class: "mail-images small" }, iconSvg("image", 14), h("span", {}, "Pictures from the web are hidden."),
            h("button", { class: "btn btn-ghost btn-sm", type: "button", onClick: () => { banner.remove(); load(true); } }, "Show pictures"));
          wrap.prepend(banner);
        }
      } catch {
        // The frame shows what it can.
      }
    })();
    load(false);
    return wrap;
  }

  async function retry(id: number): Promise<void> {
    try {
      await ctx.api.post(`/api/mail/messages/${id}/retry`);
      refreshSoon();
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  // ---- Start --------------------------------------------------------------
  async function openMessage(id: number): Promise<void> {
    try {
      const where = await ctx.api.get<{ threadId: number; folder: string; addressId: number }>(`/api/mail/messages/${id}`);
      go({ thread: where.threadId, folder: viewOf(where.folder), q: "" });
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  function apply(params: unknown): void {
    const next = parsePlace(params);
    const message = next.message;
    delete next.message;
    if (message !== undefined) void openMessage(message);
    else go(next);
  }

  view.replaceChildren(h("div", { class: "mail-empty" }, h("span", { class: "spinner" })));
  try {
    await loadOverview();
  } catch (error) {
    view.replaceChildren(h("div", { class: "error-state" }, h("div", { class: "error-title" }, "Mail could not load"), h("div", { class: "error-detail" }, apiErrorMessage(error))));
    return;
  }
  const start = parsePlace(ctx.params);
  if (start.message !== undefined) {
    void openMessage(start.message);
  } else {
    Object.assign(place, start);
    search.value = place.q;
    renderSide();
    void render();
  }

  ctx.onReopen(apply);
  ctx.onPlace(apply);
  const realtime = getRealtime(ctx.events);
  // Live: new mail and every change to it (other windows, other devices,
  // the queue), administrator settings, and addresses an account gains or
  // loses (shared addresses, group membership, a new name).
  const stops = [
    realtime.on("mail.changed", () => refreshSoon()),
    realtime.on<{ notification?: { appId?: string } }>("notification.created", (data) => {
      if (data?.notification?.appId === "mail") refreshSoon();
    }),
    realtime.on("access.changed", () => refreshSoon()),
    realtime.on("group.changed", () => refreshSoon()),
    realtime.on<{ userId?: number }>("user.changed", (data) => {
      if (!data?.userId || data.userId === ctx.store.get().user?.id) refreshSoon();
    }),
    realtime.onResync(() => refreshSoon()),
  ];

  // Refresh when the browser tab becomes visible or regains focus so mail
  // received while backgrounded shows immediately without manual reload.
  const onVisible = (): void => {
    if (document.visibilityState === "visible") refreshSoon();
  };
  const onFocus = (): void => refreshSoon();
  document.addEventListener("visibilitychange", onVisible);
  window.addEventListener("focus", onFocus);

  // Fallback poll only while the SSE stream is not connected.
  const fallbackTimer = window.setInterval(() => {
    if (document.visibilityState === "visible" && realtime.status !== "connected") {
      refreshSoon();
    }
  }, 15_000);

  // Keep open HTML email iframes aligned when the user switches dark/light theme or accent.
  const themeObserver = new MutationObserver(() => {
    for (const sync of Array.from(frameThemeSyncs)) sync();
  });
  themeObserver.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["data-theme", "data-accent"],
  });

  ctx.onDispose(() => {
    disposed = true;
    stops.forEach((stop) => stop());
    document.removeEventListener("visibilitychange", onVisible);
    window.removeEventListener("focus", onFocus);
    window.clearInterval(fallbackTimer);
    themeObserver.disconnect();
    frameThemeSyncs.clear();
  });
}

export type { MailAddress };
