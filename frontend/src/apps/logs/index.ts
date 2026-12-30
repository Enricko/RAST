// Activity Logs: who did what on the server, in plain words, newest first and
// live. Kinds and "Problems" narrow the list; more filters (a person, one
// action, dates) open under the search. The same thing done over and over is
// one row that opens. A click on a row shows everything the log knows.

import "./logs.css";

import type { AppContext } from "../../core/app";
import { apiErrorMessage } from "../../core/api";
import { banner } from "../../core/components";
import { debounce, h } from "../../core/dom";
import { formatClock, formatDateTimeSec } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { getRealtime } from "../../core/realtime";
import type { LogEntry, Page } from "../../core/types";
import { askAi, canAskAi } from "../../core/ask-ai";
import { contextMenu, copyText, modal } from "../../core/ui";
import {
  actionLabel,
  actorOf,
  dayLabel,
  dayStart,
  isLogKind,
  KINDS,
  kindOf,
  nameOf,
  runActor,
  runDetail,
  runsOf,
  runTitle,
  sentence,
  shownDetail,
  toneOf,
  type LogKind,
  type Run,
} from "./words";

/** Entries asked for at once. */
const PIECE = 100;
/** Runs fold many entries into few rows: ask on until this many rows show. */
const ROWS_WANTED = 25;
/** Most pieces fetched by themselves for that. */
const PIECES_ALONE = 4;
/** Most entries kept in the window. */
const MAX_ENTRIES = 2000;

interface Filters {
  kind: LogKind;
  problems: boolean;
  q: string;
  actor: string;
  action: string;
  from: string;
  to: string;
}

const NO_FILTERS: Filters = { kind: "all", problems: false, q: "", actor: "", action: "", from: "", to: "" };
const DAY = /^\d{4}-\d{2}-\d{2}$/;

function parseFilters(params: unknown): Filters {
  const p = (params && typeof params === "object" ? params : {}) as Record<string, unknown>;
  const text = (key: string): string => (typeof p[key] === "string" ? (p[key] as string).slice(0, 200) : "");
  const day = (key: string): string => (DAY.test(text(key)) ? text(key) : "");
  return {
    kind: isLogKind(p.kind) ? p.kind : "all",
    problems: p.problems === true,
    q: text("q"),
    actor: text("actor"),
    action: text("action"),
    from: day("from"),
    to: day("to"),
  };
}

/** Local midnight of a date field, or the last moment of that day. */
function dayEdge(value: string, end: boolean): number | undefined {
  if (!DAY.test(value)) return undefined;
  const date = new Date(`${value}T${end ? "23:59:59.999" : "00:00:00"}`);
  return Number.isFinite(date.getTime()) ? date.getTime() : undefined;
}

export function openLogs(ctx: AppContext): void {
  const isAdmin = ctx.store.isAdmin();
  const viewerId = ctx.store.get().user?.id ?? null;
  let filters = parseFilters(ctx.params);
  let entries: LogEntry[] = [];
  let more = false;
  let loading = false;
  let failure: unknown = null;
  let request: AbortController | null = null;
  /** Entries that came while the reader is further down the list. */
  let waiting = 0;
  const opened = new Set<number>();
  let disposed = false;

  ctx.setTitle("Activity Logs");
  ctx.root.classList.add("app-logs");

  // -------------------------------------------------------------- filters
  const search = h("input", { class: "lg-search-input", type: "search", placeholder: "Search names, files and details", ariaLabel: "Search the log", autocomplete: "off", spellcheck: false });
  const problems = h("button", { class: "lg-tool", type: "button", title: "Only what failed or was denied" }, iconSvg("warning", 15), h("span", {}, "Problems"));
  const filterCount = h("span", { class: "lg-count", hidden: true });
  const filterButton = h("button", { class: "lg-tool", type: "button", title: "Person, action and dates" }, iconSvg("filter", 15), h("span", {}, "Filters"), filterCount);
  const moreButton = h("button", { class: "lg-tool is-icon", type: "button", title: "More", ariaLabel: "More" }, iconSvg("more", 16));
  const kinds = h("div", { class: "lg-kinds", role: "group", ariaLabel: "Kinds of activity" });
  const actor = h("input", { class: "input", type: "search", placeholder: "Anyone", autocomplete: "off", spellcheck: false });
  const action = h("select", { class: "select" }, h("option", { value: "" }, "Any action"));
  const from = h("input", { class: "input", type: "date" });
  const to = h("input", { class: "input", type: "date" });
  const reset = h("button", { class: "btn btn-subtle btn-sm", type: "button" }, "Clear filters");
  const labelled = (label: string, input: HTMLElement): HTMLElement => h("label", { class: "lg-field" }, h("span", {}, label), input);
  const filterRow = h(
    "div",
    { class: "lg-filters", hidden: true },
    isAdmin ? labelled("Person", actor) : null,
    labelled("Action", action),
    labelled("From", from),
    labelled("To", to),
    reset,
  );
  const list = h("div", { class: "lg-list" });
  const older = h("div", { class: "lg-older" });
  const fresh = h("button", { class: "lg-fresh", type: "button", hidden: true });
  const scroller = h("div", { class: "lg-scroll", tabIndex: -1 }, list, older);
  ctx.root.replaceChildren(
    h("div", { class: "lg-bar" }, h("label", { class: "lg-search" }, iconSvg("search", 16), search), problems, filterButton, moreButton),
    kinds,
    filterRow,
    h("div", { class: "lg-body" }, fresh, scroller),
  );

  const narrowed = (): number => [filters.actor, filters.action, filters.from, filters.to].filter(Boolean).length;
  const anyFilter = (): boolean => narrowed() > 0 || filters.kind !== "all" || filters.problems || filters.q !== "";

  function showFilters(): void {
    if (document.activeElement !== search) search.value = filters.q;
    if (document.activeElement !== actor) actor.value = filters.actor;
    action.value = filters.action;
    if (action.value !== filters.action) {
      action.append(h("option", { value: filters.action }, actionLabel(filters.action)));
      action.value = filters.action;
    }
    from.value = filters.from;
    to.value = filters.to;
    problems.classList.toggle("is-on", filters.problems);
    problems.setAttribute("aria-pressed", String(filters.problems));
    const count = narrowed();
    filterCount.hidden = count === 0;
    filterCount.textContent = String(count);
    filterButton.classList.toggle("is-on", count > 0);
    filterButton.setAttribute("aria-expanded", String(!filterRow.hidden));
    reset.disabled = !anyFilter();
    kinds.replaceChildren(
      ...KINDS.filter((kind) => isAdmin || kind.id !== "server").map((kind) => {
        const on = filters.kind === kind.id;
        const button = h("button", { class: `lg-kind${on ? " is-on" : ""}`, type: "button", ariaPressed: on }, iconSvg(kind.icon, 14), h("span", {}, kind.label));
        button.addEventListener("click", () => setFilters({ kind: kind.id }));
        return button;
      }),
    );
  }

  function setFilters(next: Partial<Filters>): void {
    const before = JSON.stringify(filters);
    filters = { ...filters, ...next };
    if (JSON.stringify(filters) === before) return;
    ctx.saveState({ ...filters });
    showFilters();
    void load();
  }

  function query(): Record<string, unknown> {
    const prefixes = KINDS.find((kind) => kind.id === filters.kind)?.prefixes ?? [];
    return {
      q: filters.q || undefined,
      actor: filters.actor || undefined,
      action: filters.action || undefined,
      prefix: prefixes.length ? prefixes.join(",") : undefined,
      result: filters.problems ? "problem" : undefined,
      from: dayEdge(filters.from, false),
      to: dayEdge(filters.to, true),
    };
  }

  function fits(entry: LogEntry): boolean {
    if (!isAdmin && entry.userId !== viewerId) return false;
    if (filters.kind !== "all" && !(KINDS.find((kind) => kind.id === filters.kind)?.prefixes ?? []).some((prefix) => entry.action.startsWith(prefix))) return false;
    if (filters.problems && toneOf(entry) === "ok") return false;
    if (filters.action && entry.action !== filters.action) return false;
    if (filters.actor && !entry.username.toLowerCase().includes(filters.actor.toLowerCase())) return false;
    if (filters.q && !`${entry.objectPath}\n${entry.detail}`.toLowerCase().includes(filters.q.toLowerCase())) return false;
    const after = dayEdge(filters.from, false);
    const before = dayEdge(filters.to, true);
    return (after === undefined || entry.createdAt >= after) && (before === undefined || entry.createdAt <= before);
  }

  // ----------------------------------------------------------------- data
  /** The newest entries for the filters; what was asked for before is dropped. */
  async function load(quiet = false): Promise<void> {
    if (disposed) return;
    request?.abort();
    const mine = new AbortController();
    request = mine;
    loading = true;
    failure = null;
    if (!quiet) {
      entries = [];
      more = false;
      waiting = 0;
      opened.clear();
      scroller.scrollTop = 0;
    }
    render();
    try {
      const first = await ctx.api.get<Page<LogEntry>>("/api/logs", { ...query(), perPage: PIECE }, { signal: mine.signal });
      let got = first.items;
      more = first.total > got.length;
      if (quiet && entries.length) {
        // After a lost connection: what is new goes on top of what is read.
        const known = new Set(entries.map((entry) => entry.id));
        const news = got.filter((entry) => !known.has(entry.id));
        if (news.length < got.length) {
          got = [...news, ...entries];
          more = first.total > got.length;
        }
      }
      entries = got;
      for (let piece = 1; more && !quiet && piece < PIECES_ALONE && runsOf(entries).length < ROWS_WANTED; piece += 1) await loadPiece(mine.signal);
    } catch (error) {
      if (mine.signal.aborted) return;
      failure = error;
    } finally {
      if (request === mine) {
        request = null;
        loading = false;
        render();
      }
    }
  }

  async function loadPiece(signal: AbortSignal): Promise<void> {
    const last = entries[entries.length - 1];
    if (!last) return;
    const before = `${last.createdAt}:${last.id}`;
    const next = await ctx.api.get<Page<LogEntry>>("/api/logs", { ...query(), before, perPage: PIECE }, { signal });
    entries = [...entries, ...next.items];
    more = next.total > next.items.length && next.items.length > 0 && entries.length < MAX_ENTRIES;
  }

  async function loadOlder(): Promise<void> {
    if (loading || !more || disposed) return;
    const mine = new AbortController();
    request = mine;
    loading = true;
    renderOlder();
    try {
      await loadPiece(mine.signal);
    } catch (error) {
      if (mine.signal.aborted) return;
      ctx.toast.error(`Could not load older activity: ${apiErrorMessage(error)}`);
    } finally {
      if (request === mine) {
        request = null;
        loading = false;
        render();
      }
    }
  }

  // ----------------------------------------------------------------- list
  function words(entry: LogEntry): HTMLElement {
    const { before, name, after } = sentence(entry);
    const detail = shownDetail(entry);
    return h(
      "span",
      { class: "lg-what" },
      h("span", { class: "lg-words" }, before, name ? " " : null, name ? h("strong", {}, name) : null, after ? ` ${after}` : null),
      detail ? h("span", { class: "lg-detail" }, detail) : null,
    );
  }

  function tag(tone: "failed" | "denied", count = 0): HTMLElement {
    const text = tone === "denied" ? "Denied" : "Failed";
    return h("span", { class: `lg-tag is-${tone}` }, count ? `${count} ${text.toLowerCase()}` : text);
  }

  function row(entry: LogEntry, inRun = false): HTMLElement {
    const tone = toneOf(entry);
    const el = h(
      "button",
      { class: `lg-row${tone === "ok" ? "" : ` is-${tone}`}${inRun ? " is-inner" : ""}`, type: "button", dataset: { id: String(entry.id) } },
      h("time", { class: "lg-time", title: formatDateTimeSec(entry.createdAt) }, formatClock(entry.createdAt)),
      h("span", { class: "lg-icon" }, iconSvg(tone === "ok" ? kindOf(entry.action).icon : "warning", 15)),
      h("span", { class: "lg-who" }, actorOf(entry)),
      words(entry),
      tone === "ok" ? null : tag(tone),
      h("span", { class: "lg-ip" }, entry.ip),
    );
    el.addEventListener("click", () => showDetails(entry));
    return el;
  }

  function runRow(run: Run): HTMLElement {
    const newest = run[0]!;
    const oldest = run[run.length - 1]!;
    const isOpen = opened.has(oldest.id);
    const failed = run.filter((entry) => toneOf(entry) === "failed").length;
    const denied = run.filter((entry) => toneOf(entry) === "denied").length;
    const bad = failed + denied === run.length;
    const detail = runDetail(run);
    const times = formatClock(oldest.createdAt) === formatClock(newest.createdAt) ? "" : `since ${formatClock(oldest.createdAt)}`;
    const el = h(
      "button",
      { class: `lg-row is-run${bad ? " is-failed" : ""}`, type: "button", ariaExpanded: isOpen, dataset: { id: `run-${oldest.id}` } },
      h("time", { class: "lg-time", title: `${formatDateTimeSec(oldest.createdAt)} – ${formatDateTimeSec(newest.createdAt)}` }, formatClock(newest.createdAt)),
      h("span", { class: "lg-icon" }, iconSvg(bad ? "warning" : kindOf(newest.action).icon, 15)),
      h("span", { class: "lg-who", title: [...new Set(run.map(actorOf))].slice(0, 12).join(", ") }, runActor(run)),
      h("span", { class: "lg-what" }, h("span", { class: "lg-words" }, runTitle(run)), h("span", { class: "lg-detail" }, [times, detail].filter(Boolean).join(" · "))),
      failed ? tag("failed", failed) : denied ? tag("denied", denied) : null,
      h("span", { class: "lg-fold" }, iconSvg(isOpen ? "chevronUp" : "chevronDown", 15)),
    );
    el.addEventListener("click", () => {
      if (isOpen) opened.delete(oldest.id);
      else opened.add(oldest.id);
      render();
    });
    return el;
  }

  function render(): void {
    if (disposed) return;
    const focused = (document.activeElement as HTMLElement | null)?.closest<HTMLElement>(".lg-row")?.dataset.id;
    const nodes: Node[] = [];
    if (failure) {
      const retry = h("button", { class: "btn btn-sm", type: "button" }, "Try again");
      retry.addEventListener("click", () => void load());
      nodes.push(banner({ kind: "error", title: "The log could not be loaded", message: apiErrorMessage(failure), action: retry }));
    } else if (!entries.length) {
      nodes.push(loading ? skeleton() : nothing());
    }
    let day = 0;
    let section: HTMLElement | null = null;
    for (const run of runsOf(entries)) {
      const start = dayStart(run[0]!.createdAt);
      if (start !== day || !section) {
        day = start;
        section = h("section", { class: "lg-day" }, h("h3", { class: "lg-day-title" }, dayLabel(start)));
        nodes.push(section);
      }
      if (run.length === 1) section.append(row(run[0]!));
      else {
        section.append(runRow(run));
        if (opened.has(run[run.length - 1]!.id)) section.append(h("div", { class: "lg-inner" }, ...run.map((entry) => row(entry, true))));
      }
    }
    list.replaceChildren(...nodes);
    list.setAttribute("aria-busy", String(loading));
    if (focused) [...list.querySelectorAll<HTMLElement>(".lg-row")].find((el) => el.dataset.id === focused)?.focus({ preventScroll: true });
    renderOlder();
    fresh.hidden = waiting === 0;
    fresh.replaceChildren(iconSvg("arrowUp", 14), h("span", {}, waiting === 1 ? "1 new entry" : `${waiting} new entries`));
  }

  function renderOlder(): void {
    if (!entries.length) older.replaceChildren();
    else if (loading) older.replaceChildren(h("span", { class: "spinner spinner-sm" }), h("span", {}, "Loading…"));
    else if (more) {
      const button = h("button", { class: "btn btn-sm", type: "button" }, "Show older");
      button.addEventListener("click", () => void loadOlder());
      older.replaceChildren(button);
    } else older.replaceChildren(h("span", {}, entries.length >= MAX_ENTRIES ? "Narrow the list with the filters to see older activity." : "That is everything."));
  }

  function skeleton(): HTMLElement {
    return h("div", { class: "lg-day", ariaHidden: true }, ...Array.from({ length: 9 }, () => h("div", { class: "lg-row is-loading" }, h("div", { class: "skeleton-line" }))));
  }

  function nothing(): HTMLElement {
    const clearAll = h("button", { class: "btn btn-sm", type: "button" }, "Clear filters");
    clearAll.addEventListener("click", () => setFilters(NO_FILTERS));
    const plain = !anyFilter();
    return h(
      "div",
      { class: "lg-empty" },
      iconSvg(filters.problems ? "check" : "logs", 30),
      h("strong", {}, plain ? "Nothing here yet" : filters.problems && !narrowed() && !filters.q ? "No problems" : "Nothing matches"),
      h("span", { class: "muted" }, plain ? "Sign-ins, file changes and settings show up here as they happen." : filters.problems && !narrowed() && !filters.q ? "Everything in this list worked out." : "New activity that matches appears by itself."),
      plain ? null : clearAll,
    );
  }

  // -------------------------------------------------------------- details
  function showDetails(entry: LogEntry): void {
    const facts: Array<[string, string]> = [
      ["When", formatDateTimeSec(entry.createdAt)],
      ["Who", `${actorOf(entry)}${entry.userId ? ` (account ${entry.userId})` : ""}`],
      ["About", entry.objectPath || nameOf(entry)],
      ["Result", { ok: "Worked", failed: "Failed", denied: "Denied" }[toneOf(entry)]],
      ["Details", entry.detail],
      ["Address", entry.ip],
      ["Entry", [String(entry.id), entry.action, [entry.objectType, entry.objectId].filter(Boolean).join(" ")].filter(Boolean).join(" · ")],
    ];
    const known = facts.filter(([, value]) => value);
    const text = known.map(([label, value]) => `${label}: ${value}`).join("\n");
    const { before, name, after } = sentence(entry);
    const body = h(
      "div",
      { class: "col" },
      h("dl", { class: "kv lg-facts" }, ...known.flatMap(([label, value]) => [h("dt", {}, label), h("dd", {}, value)])),
    );
    const actions = [
      {
        label: "Copy",
        variant: "ghost" as const,
        keepOpen: true,
        onClick: () => void copyText(text).then((ok) => (ok ? ctx.toast.success("Copied") : ctx.toast.error("The browser kept the clipboard closed"))),
      },
      ...(canAskAi(ctx) ? [{ label: "Ask AI", variant: "ghost" as const, onClick: () => askAi(ctx, `About this entry of my RAST server's activity log:\n${text}\n\n`) }] : []),
      { label: "Close", variant: "primary" as const, onClick: () => {} },
    ];
    modal({ session: ctx.dialog("entry", { entry }), within: ctx.root, title: [before, name, after].filter(Boolean).join(" "), body, wide: true, actions });
  }

  ctx.onDialog("entry", (params) => {
    const { entry } = (params ?? {}) as { entry?: LogEntry };
    if (entry && typeof entry.id === "number" && typeof entry.action === "string") showDetails(entry);
  });

  // --------------------------------------------------------------- events
  const typed = debounce(() => setFilters({ q: search.value.trim(), actor: actor.value.trim() }), 280);
  search.addEventListener("input", typed);
  actor.addEventListener("input", typed);
  action.addEventListener("change", () => setFilters({ action: action.value }));
  const dates = (): void => {
    // Dates the other way round mean the same days.
    const [a, b] = from.value && to.value && from.value > to.value ? [to.value, from.value] : [from.value, to.value];
    setFilters({ from: a, to: b });
  };
  from.addEventListener("change", dates);
  to.addEventListener("change", dates);
  problems.addEventListener("click", () => setFilters({ problems: !filters.problems }));
  reset.addEventListener("click", () => setFilters(NO_FILTERS));
  filterButton.addEventListener("click", () => {
    filterRow.hidden = !filterRow.hidden;
    showFilters();
    if (!filterRow.hidden) filterRow.querySelector<HTMLElement>("input, select")?.focus();
  });
  moreButton.addEventListener("click", () => {
    const rect = moreButton.getBoundingClientRect();
    contextMenu(rect.right, rect.bottom + 2, [{ label: anyFilter() ? "Download this list (CSV)" : "Download as CSV", icon: "download", onClick: download }], { ariaLabel: "Activity Logs" });
  });

  function download(): void {
    const params = new URLSearchParams();
    for (const [key, value] of Object.entries(query())) if (value !== undefined) params.set(key, String(value));
    const link = h("a", { href: `/api/logs/export?${params.toString()}`, download: "rast-activity-logs.csv", rel: "noopener" });
    link.click();
    ctx.toast.info("Download started: the newest 10,000 entries of this list");
  }

  fresh.addEventListener("click", () => {
    waiting = 0;
    scroller.scrollTop = 0;
    render();
  });
  scroller.addEventListener("scroll", () => {
    if (scroller.scrollTop <= 6 && waiting) {
      waiting = 0;
      fresh.hidden = true;
    }
    if (scroller.scrollTop + scroller.clientHeight > scroller.scrollHeight - 240) void loadOlder();
  });

  async function loadActions(): Promise<void> {
    try {
      const { items } = await ctx.api.get<{ items: string[] }>("/api/logs/actions");
      if (disposed) return;
      const groups = KINDS.slice(1).map((kind) => {
        const options = items
          .filter((name) => kindOf(name).id === kind.id)
          .map((name) => ({ name, label: actionLabel(name) }))
          .sort((a, b) => a.label.localeCompare(b.label));
        if (!options.length) return null;
        const group = document.createElement("optgroup");
        group.label = kind.label;
        group.append(...options.map(({ name, label }) => h("option", { value: name }, label)));
        return group;
      });
      action.replaceChildren(h("option", { value: "" }, "Any action"), ...groups.filter((group) => group !== null));
      showFilters();
    } catch {
      // The list works without it.
    }
  }

  const drawSoon = debounce(render, 150);
  function arrived(entry: LogEntry | null | undefined): void {
    if (disposed || !entry || typeof entry.id !== "number" || !fits(entry) || entries.some((known) => known.id === entry.id)) return;
    const at = entries.findIndex((known) => known.createdAt < entry.createdAt || (known.createdAt === entry.createdAt && known.id < entry.id));
    entries.splice(at < 0 ? entries.length : at, 0, entry);
    if (scroller.scrollTop <= 6) {
      drawSoon();
      return;
    }
    waiting += 1;
    inPlace(render);
  }

  /** Draw while someone reads further down: the line at the top stays there. */
  function inPlace(draw: () => void): void {
    const rows = (): HTMLElement[] => [...list.querySelectorAll<HTMLElement>(".lg-row")];
    const edge = scroller.getBoundingClientRect().top;
    const line = rows().find((el) => el.getBoundingClientRect().bottom > edge);
    const was = line?.getBoundingClientRect().top ?? 0;
    draw();
    const now = line && rows().find((el) => el.dataset.id === line.dataset.id);
    if (now) scroller.scrollTop += now.getBoundingClientRect().top - was;
  }

  const realtime = getRealtime(ctx.events);
  const stops = [realtime.on<LogEntry>("audit.created", arrived), realtime.onResync(() => void load(true))];
  // "Today" becomes "Yesterday" while the window stays open.
  const midnight = window.setInterval(() => {
    const title = list.querySelector(".lg-day-title");
    if (title && entries[0] && title.textContent !== dayLabel(entries[0].createdAt)) render();
  }, 60_000);
  const follow = (params: unknown): void => setFilters(parseFilters(params));
  ctx.onPlace(follow);
  ctx.onReopen((params) => {
    if (params) follow(params);
  });
  ctx.onDispose(() => {
    disposed = true;
    request?.abort();
    window.clearInterval(midnight);
    for (const stop of stops) stop();
  });

  filterRow.hidden = narrowed() === 0;
  showFilters();
  void load();
  void loadActions();
  // On a phone that would open the keyboard over the list.
  if (!window.matchMedia("(pointer: coarse)").matches) {
    window.setTimeout(() => {
      if (!disposed) search.focus({ preventScroll: true });
    }, 60);
  }
}
