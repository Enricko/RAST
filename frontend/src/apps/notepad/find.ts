// Notepad's find and replace card, over the top right of the text as in
// Windows Notepad. Typing looks for the words from the caret on; Enter goes
// to the next match, Shift+Enter to the one before. While the card has the
// keyboard, a box shows the current match in the text (a text box shows its
// selection only while it has the keyboard itself).

import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { contextMenu } from "../../core/ui";
import { scrollToBox, textBox } from "./measure";
import { countMatches, findMatch, MAX_COUNTED, replaceEvery, searchFor, type FindOptions, type Match } from "./text";

export interface FindPrefs extends FindOptions {
  wrapAround: boolean;
}

export interface FindHost {
  /** The text box in view, or null while there is none. */
  area(): HTMLTextAreaElement | null;
  /** Whether the text in view may be changed. */
  editable(): boolean;
  /** Put `text` over start..end as one step Undo takes back. */
  edit(start: number, end: number, text: string): void;
  /** Put `text` over the whole text as one step Undo takes back. */
  replaceAll(text: string): void;
  prefs(): FindPrefs;
  setPrefs(next: FindPrefs): void;
  /** A short word on what happened, for the status bar. */
  say(text: string): void;
}

const numbers = new Intl.NumberFormat();

export class FindBar {
  readonly el: HTMLElement;
  /** The box over the current match, a sibling of the text boxes. */
  readonly hit: HTMLElement;
  private readonly findInput: HTMLInputElement;
  private readonly replaceInput: HTMLInputElement;
  private readonly countEl: HTMLElement;
  private readonly toggle: HTMLButtonElement;
  private readonly replaceRow: HTMLElement;
  private readonly replaceButtons: HTMLButtonElement[];
  private current: Match | null = null;
  private bound: HTMLTextAreaElement | null = null;
  private typing: number | undefined;
  private counting: number | undefined;
  private readonly onScroll = () => this.placeHit();
  private readonly onAreaFocus = () => this.hit.classList.add("hidden");
  private readonly onAreaBlur = () => this.placeHit();

  constructor(private readonly host: FindHost) {
    this.findInput = h("input", { class: "np-find-input", type: "search", placeholder: "Find", ariaLabel: "Find", spellcheck: false, autocomplete: "off" });
    this.replaceInput = h("input", { class: "np-find-input", type: "text", placeholder: "Replace with", ariaLabel: "Replace with", spellcheck: false, autocomplete: "off" });
    this.countEl = h("span", { class: "np-find-count", ariaLive: "polite" });
    this.toggle = h("button", { class: "np-find-btn np-find-toggle", type: "button", title: "Replace (Ctrl+H)", ariaLabel: "Show replace", ariaExpanded: false }, iconSvg("chevronRight", 14));
    const prev = this.button("chevronUp", "Previous match (Shift+F3)", () => this.next(true));
    const next = this.button("chevronDown", "Next match (F3)", () => this.next(false));
    const options = this.button("more", "Find options", () => this.optionsMenu(options));
    options.setAttribute("aria-haspopup", "menu");
    const close = this.button("close", "Close (Esc)", () => this.close(true));
    const replaceOne = h("button", { class: "btn btn-sm", type: "button" }, "Replace");
    const replaceAll = h("button", { class: "btn btn-sm", type: "button" }, "Replace all");
    replaceOne.addEventListener("click", () => this.replaceCurrent());
    replaceAll.addEventListener("click", () => this.replaceEverything());
    this.replaceButtons = [replaceOne, replaceAll];
    this.replaceRow = h("div", { class: "np-find-row np-find-replace hidden" }, this.replaceInput, replaceOne, replaceAll);
    this.el = h(
      "div",
      { class: "np-find hidden", role: "search", ariaLabel: "Find and replace", dataset: { sync: "off" } },
      h("div", { class: "np-find-row" }, this.toggle, this.findInput, this.countEl, prev, next, options, close),
      this.replaceRow,
    );
    this.hit = h("div", { class: "np-hit hidden", ariaHidden: true });

    this.toggle.addEventListener("click", () => this.showReplace(this.replaceRow.classList.contains("hidden")));
    this.findInput.addEventListener("input", () => {
      window.clearTimeout(this.typing);
      this.typing = window.setTimeout(() => this.lookFromCaret(), 120);
    });
    for (const input of [this.findInput, this.replaceInput]) {
      input.addEventListener("keydown", (event) => this.onKey(event, input));
    }
  }

  isOpen(): boolean {
    return !this.el.classList.contains("hidden");
  }

  /** Open the card on `mode`, with `seed` (the selected words) to look for. */
  open(mode: "find" | "replace", seed?: string): void {
    this.el.classList.remove("hidden");
    this.showReplace(mode === "replace");
    if (seed && !seed.includes("\n") && seed.length <= 200) this.findInput.value = seed;
    this.bind();
    const input = mode === "replace" && this.findInput.value !== "" ? this.replaceInput : this.findInput;
    input.focus();
    input.select();
    this.lookFromCaret();
  }

  /** Close the card; `focusText` hands the keyboard back with the match selected. */
  close(focusText = false): void {
    if (!this.isOpen()) return;
    this.el.classList.add("hidden");
    this.hit.classList.add("hidden");
    const area = this.host.area();
    if (focusText && area) {
      area.focus({ preventScroll: true });
      if (this.current) area.setSelectionRange(this.current.start, this.current.end);
    }
  }

  /** F3 and Shift+F3: the next match of what was looked for last. */
  next(backwards: boolean): void {
    const area = this.host.area();
    const search = this.search();
    if (!area || !search) {
      if (!this.isOpen()) this.open("find", this.selectedText());
      return;
    }
    const text = area.value;
    const from = backwards ? (this.current?.start ?? area.selectionStart) : (this.current?.end ?? area.selectionEnd);
    this.goTo(findMatch(text, search, from, backwards, this.host.prefs().wrapAround));
  }

  /** The text, the tab or the layout changed: count again, move the box. */
  refresh(): void {
    this.bind();
    const area = this.host.area();
    if (this.current && area && !this.matchesAt(area.value, this.current)) this.current = null;
    this.scheduleCount();
    this.placeHit();
    const editable = this.host.editable();
    for (const button of this.replaceButtons) button.disabled = !editable;
    this.replaceInput.disabled = !editable;
  }

  dispose(): void {
    window.clearTimeout(this.typing);
    window.clearTimeout(this.counting);
    this.bind(true);
  }

  // ------------------------------------------------------------- internals

  private button(icon: string, label: string, run: () => void): HTMLButtonElement {
    const button = h("button", { class: "np-find-btn", type: "button", title: label, ariaLabel: label }, iconSvg(icon, 14));
    button.addEventListener("click", run);
    return button;
  }

  private bind(off = false): void {
    const area = off ? null : this.host.area();
    if (area === this.bound) return;
    if (this.bound) {
      this.bound.removeEventListener("scroll", this.onScroll);
      this.bound.removeEventListener("focus", this.onAreaFocus);
      this.bound.removeEventListener("blur", this.onAreaBlur);
    }
    this.bound = area;
    this.current = null;
    if (area) {
      area.addEventListener("scroll", this.onScroll, { passive: true });
      area.addEventListener("focus", this.onAreaFocus);
      area.addEventListener("blur", this.onAreaBlur);
    }
  }

  private showReplace(on: boolean): void {
    this.replaceRow.classList.toggle("hidden", !on);
    this.toggle.setAttribute("aria-expanded", String(on));
    this.toggle.setAttribute("aria-label", on ? "Hide replace" : "Show replace");
    this.toggle.classList.toggle("is-open", on);
  }

  private search(): RegExp | null {
    return searchFor(this.findInput.value, this.host.prefs());
  }

  private selectedText(): string {
    const area = this.host.area();
    return area ? area.value.slice(area.selectionStart, area.selectionEnd) : "";
  }

  private onKey(event: KeyboardEvent, input: HTMLInputElement): void {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      this.close(true);
    } else if (event.key === "Enter") {
      event.preventDefault();
      if (input === this.replaceInput) {
        if (event.ctrlKey || event.metaKey || event.altKey) this.replaceEverything();
        else this.replaceCurrent();
      } else {
        this.next(event.shiftKey);
      }
    } else if (event.key === "F3") {
      event.preventDefault();
      event.stopPropagation();
      this.next(event.shiftKey);
    }
  }

  /** Typing in the find box: the first match from where the caret is. */
  private lookFromCaret(): void {
    const area = this.host.area();
    const search = this.search();
    if (!area || !search) {
      this.current = null;
      this.placeHit();
      this.scheduleCount();
      return;
    }
    const from = Math.min(area.selectionStart, this.current?.start ?? area.selectionStart);
    this.goTo(findMatch(area.value, search, from, false, true));
  }

  private goTo(match: Match | null): void {
    const area = this.host.area();
    this.current = match;
    if (area && match) {
      area.setSelectionRange(match.start, match.end);
      const box = textBox(area, match.start, match.end);
      if (box) scrollToBox(area, box);
    }
    this.placeHit();
    this.scheduleCount(0);
  }

  private matchesAt(text: string, match: Match): boolean {
    const search = this.search();
    if (!search) return false;
    search.lastIndex = match.start;
    const found = search.exec(text);
    return Boolean(found && found.index === match.start && found[0].length === match.end - match.start);
  }

  private placeHit(): void {
    const area = this.host.area();
    const show = Boolean(this.isOpen() && area && this.current && document.activeElement !== area);
    this.hit.classList.toggle("hidden", !show);
    if (!show || !area || !this.current) return;
    const box = textBox(area, this.current.start, this.current.end);
    if (!box) {
      this.hit.classList.add("hidden");
      return;
    }
    const top = area.offsetTop + box.top - area.scrollTop;
    const left = area.offsetLeft + box.left - area.scrollLeft;
    const visible = top + box.height > area.offsetTop && top < area.offsetTop + area.clientHeight;
    this.hit.classList.toggle("hidden", !visible);
    this.hit.style.transform = `translate(${Math.round(left)}px, ${Math.round(top)}px)`;
    this.hit.style.width = `${Math.round(box.width)}px`;
    this.hit.style.height = `${Math.round(box.height)}px`;
  }

  private scheduleCount(wait = 150): void {
    window.clearTimeout(this.counting);
    this.counting = window.setTimeout(() => this.drawCount(), wait);
  }

  private drawCount(): void {
    const area = this.host.area();
    const search = this.search();
    if (!this.isOpen() || !area || !search) {
      this.countEl.textContent = "";
      return;
    }
    const { total, index, capped } = countMatches(area.value, search, this.current?.start ?? null);
    const all = capped ? `${numbers.format(MAX_COUNTED)}+` : numbers.format(total);
    this.countEl.textContent = total === 0 ? "0 results" : index > 0 ? `${numbers.format(index)} of ${all}` : `${all} found`;
    this.el.classList.toggle("is-empty", total === 0);
  }

  private optionsMenu(anchor: HTMLElement): void {
    const prefs = this.host.prefs();
    const flip = (next: Partial<FindPrefs>) => {
      this.host.setPrefs({ ...prefs, ...next });
      this.current = null;
      this.lookFromCaret();
      this.findInput.focus();
    };
    contextMenu(0, 0, [
      { label: "Match case", checked: prefs.matchCase, onClick: () => flip({ matchCase: !prefs.matchCase }) },
      { label: "Whole words", checked: prefs.wholeWord, onClick: () => flip({ wholeWord: !prefs.wholeWord }) },
      { label: "Wrap around", checked: prefs.wrapAround, onClick: () => flip({ wrapAround: !prefs.wrapAround }) },
    ], { anchor, ariaLabel: "Find options" });
  }

  private replaceCurrent(): void {
    const area = this.host.area();
    const search = this.search();
    if (!area || !search || !this.host.editable()) return;
    const selected = { start: area.selectionStart, end: area.selectionEnd };
    const here = this.current && this.matchesAt(area.value, this.current) ? this.current : this.matchesAt(area.value, selected) && selected.end > selected.start ? selected : null;
    if (!here) {
      this.next(false);
      return;
    }
    const replacement = this.replaceInput.value;
    this.host.edit(here.start, here.end, replacement);
    this.replaceInput.focus({ preventScroll: true });
    const after = here.start + replacement.length;
    this.current = null;
    this.goTo(findMatch(area.value, search, after, false, this.host.prefs().wrapAround));
  }

  private replaceEverything(): void {
    const area = this.host.area();
    const search = this.search();
    if (!area || !search || !this.host.editable()) return;
    const { text, count } = replaceEvery(area.value, search, this.replaceInput.value);
    if (count === 0) {
      this.host.say("0 results");
      return;
    }
    this.host.replaceAll(text);
    this.replaceInput.focus({ preventScroll: true });
    this.current = null;
    this.placeHit();
    this.scheduleCount(0);
    this.host.say(`${numbers.format(count)} replaced`);
  }
}
