// Resource Monitor → Programs: what every service, container and account of
// the server uses, the busiest first. The server looks only when asked, so
// the list is read every few seconds while someone can see it.

import type { AppContext } from "../../core/app";
import { clear, h } from "../../core/dom";
import { formatBytes, formatPercent, formatSpeed } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { level } from "./model";

export interface ProgramUse {
  sort: "service" | "container" | "webapp" | "account";
  name: string;
  label: string;
  /** Share of the whole server. */
  cpuPercent: number;
  memoryBytes: number;
  swapBytes: number;
  readBytesPerSec: number;
  writeBytesPerSec: number;
  tasks: number;
  /** Overload protection holds it now. */
  limited: boolean;
}

export type ProgramSort = "cpu" | "memory" | "disk" | "name";

const EVERY_MS = 5000;
/** Rows before "Show all". */
const SHORT = 20;

const KIND: Record<ProgramUse["sort"], { label: string; icon: string }> = {
  service: { label: "Service", icon: "settings" },
  container: { label: "Container", icon: "docker" },
  webapp: { label: "Web app", icon: "browser" },
  account: { label: "Account", icon: "user" },
};

const disk = (one: ProgramUse): number => one.readBytesPerSec + one.writeBytesPerSec;

/** In the chosen order; what is equal in it goes by memory, then by name. */
export function sortPrograms(list: ProgramUse[], key: ProgramSort, descending: boolean): ProgramUse[] {
  const by: Record<ProgramSort, (a: ProgramUse, b: ProgramUse) => number> = {
    // As it is shown: a hundredth of a percent more moves no row.
    cpu: (a, b) => Math.round(a.cpuPercent * 10) - Math.round(b.cpuPercent * 10),
    memory: (a, b) => a.memoryBytes - b.memoryBytes,
    disk: (a, b) => disk(a) - disk(b),
    name: (a, b) => a.label.localeCompare(b.label, undefined, { sensitivity: "base" }),
  };
  const sign = descending ? -1 : 1;
  return [...list].sort((a, b) => sign * by[key](a, b) || b.memoryBytes - a.memoryBytes || a.label.localeCompare(b.label) || a.name.localeCompare(b.name));
}

export function filterPrograms(list: ProgramUse[], text: string): ProgramUse[] {
  const words = text.toLowerCase().split(/\s+/).filter(Boolean);
  if (!words.length) return list;
  return list.filter((one) => {
    const about = `${one.label} ${one.name} ${KIND[one.sort]?.label ?? ""}`.toLowerCase();
    return words.every((word) => about.includes(word));
  });
}

/** The list, read while `wanted` says that someone looks. */
export class ProgramsReader {
  items: ProgramUse[] = [];
  /** `null` until the server answered; false when it does not count them. */
  available: boolean | null = null;
  private askedAt = 0;
  private asking = false;

  constructor(
    private readonly ctx: AppContext,
    private readonly wanted: () => boolean,
    private readonly changed: () => void,
  ) {}

  /** Call it as often as you like: it asks when it is time. */
  async look(now = false): Promise<void> {
    if (this.asking || this.available === false || !this.wanted()) return;
    if (!now && Date.now() - this.askedAt < EVERY_MS - 300) return;
    this.asking = true;
    this.askedAt = Date.now();
    try {
      const answer = await this.ctx.api.get<{ available: boolean; items: ProgramUse[] }>("/api/monitor/programs");
      this.available = answer.available && answer.items.length > 0;
      this.items = answer.items;
      this.changed();
    } catch {
      // The next look comes in a moment; what was read stays.
    } finally {
      this.asking = false;
    }
  }
}

/** The page: a search over it, the table, and a button for the rest. */
export class ProgramsPage {
  readonly el: HTMLElement;
  private readonly search = h("input", { class: "input mon-prog-search", type: "search", placeholder: "Search programs", ariaLabel: "Search programs", autocomplete: "off", spellcheck: false });
  private readonly host = h("div", { class: "mon-live" });
  private sort: ProgramSort = "cpu";
  private descending = true;
  private all = false;

  constructor(
    private readonly ctx: AppContext,
    private readonly reader: ProgramsReader,
  ) {
    this.search.addEventListener("input", () => this.render());
    this.el = h("div", { class: "mon-prog" }, this.search, this.host);
    this.render();
  }

  render(): void {
    const { items, available } = this.reader;
    this.search.hidden = items.length <= 8;
    if (available === null) {
      this.host.replaceChildren(h("div", { class: "mon-empty small muted" }, "Looking at what runs…"));
      return;
    }
    const found = sortPrograms(filterPrograms(items, this.search.value), this.sort, this.descending);
    const shown = this.all || this.search.value.trim() ? found : found.slice(0, SHORT);
    const focused = (document.activeElement as HTMLElement | null)?.dataset.sort;
    clear(this.host);
    this.host.append(this.table(shown));
    if (!found.length) this.host.append(h("div", { class: "mon-empty small muted" }, "No program has that name."));
    if (found.length > shown.length) {
      const more = h("button", { class: "btn btn-sm mon-prog-all", type: "button" }, `Show all ${found.length}`);
      more.addEventListener("click", () => {
        this.all = true;
        this.render();
      });
      this.host.append(more);
    }
    if (focused) this.host.querySelector<HTMLElement>(`[data-sort="${focused}"]`)?.focus({ preventScroll: true });
  }

  private head(label: string, key: ProgramSort, numeric: boolean, extra = ""): HTMLElement {
    const active = this.sort === key;
    const button = h(
      "button",
      { class: `mon-sort${active ? " is-active" : ""}`, type: "button", title: `Sort by ${label.toLowerCase()}`, dataset: { sort: key } },
      label,
      active ? iconSvg(this.descending ? "chevronDown" : "chevronUp", 11) : null,
    );
    button.addEventListener("click", () => {
      if (active) this.descending = !this.descending;
      else {
        this.sort = key;
        this.descending = key !== "name";
      }
      this.render();
    });
    const cell = h("th", { class: `${numeric ? "num" : ""} ${extra}`.trim() }, button);
    if (active) cell.setAttribute("aria-sort", this.descending ? "descending" : "ascending");
    return cell;
  }

  private table(list: ProgramUse[]): HTMLElement {
    return h(
      "div",
      { class: "table-wrap mon-table-wrap" },
      h(
        "table",
        { class: "table mon-table" },
        h("thead", {}, h("tr", {}, this.head("Program", "name", false), this.head("CPU", "cpu", true), this.head("Memory", "memory", true), this.head("Disk", "disk", true, "mon-prog-disk"))),
        h("tbody", {}, ...list.map((one) => this.row(one))),
      ),
    );
  }

  private row(one: ProgramUse): HTMLElement {
    const kind = KIND[one.sort] ?? KIND.service;
    const about = [kind.label, one.label === one.name ? "" : one.name, `${one.tasks} thread${one.tasks === 1 ? "" : "s"}`].filter(Boolean).join(" · ");
    const limited = one.limited ? h("button", { class: "badge warn mon-prog-limited", type: "button", title: "Overload protection holds it now" }, "Limited") : null;
    limited?.addEventListener("click", () => this.ctx.openApp("controlpanel", { tab: "overload" }));
    return h(
      "tr",
      { title: about },
      h(
        "td",
        { class: "mon-prog-name" },
        h("span", { class: "mon-prog-who" }, h("span", { class: "mon-prog-icon", title: kind.label }, iconSvg(kind.icon, 15)), h("span", { class: "mon-prog-label" }, one.label), limited),
      ),
      h("td", { class: "num" }, h("div", { class: "mon-inline-meter is-right" }, bar(one.cpuPercent), h("span", {}, formatPercent(one.cpuPercent, 1)))),
      h("td", { class: "num", title: one.swapBytes ? `${formatBytes(one.swapBytes)} more in the swap` : "" }, formatBytes(one.memoryBytes)),
      h("td", { class: "num mon-prog-disk", title: `Reads ${formatSpeed(one.readBytesPerSec)}, writes ${formatSpeed(one.writeBytesPerSec)}` }, disk(one) > 0 ? formatSpeed(disk(one)) : h("span", { class: "muted" }, "—")),
    );
  }
}

function bar(percent: number): HTMLElement {
  const fill = h("div", { class: `mon-meter-fill is-${level(percent, 50, 80)}` });
  fill.style.width = `${Math.min(100, Math.max(0, percent)).toFixed(1)}%`;
  return h("div", { class: "mon-meter" }, fill);
}
