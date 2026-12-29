// The texts that several people type at once, one per field: what is typed
// here goes to the others as it is typed, and theirs into the field here,
// with the cursor where it was (see text.ts for how the words are put
// together).

import { SharedText, spliceBetween, type Splice } from "./text";

/** What a page's fields can do for this. */
export interface TextFields {
  /** What stands in a field (null: this page does not show it). */
  read(window: string, field: string): string | null;
  /** Put a splice into the field, as typed by somebody else. */
  write(window: string, field: string, splice: Splice): void;
  /** Somebody composes a letter in the field (Chinese, Japanese): it is left alone until it stands. */
  composing(window: string, field: string): boolean;
}

interface Shown {
  window: string;
  field: string;
  text: SharedText;
  /** Words that wait for a letter to stand. */
  waiting: Array<() => void>;
}

/** Texts kept for fields that nobody types in: enough for what is open. */
const MAX_TEXTS = 64;

export const textKey = (window: string, field: string): string => `${window}/${field}`;

export class SharedTexts {
  private readonly texts = new Map<string, Shown>();
  /** Texts that were asked for: this page shows the field, and somebody typed in it. */
  private readonly asked = new Set<string>();

  /** Texts whose words go out in a moment. */
  private readonly soon = new Set<string>();

  constructor(
    private readonly fields: TextFields,
    private readonly say: (word: Record<string, unknown>) => void,
    private readonly later: (act: () => void) => void = (act) => void window.setTimeout(act, 0),
  ) {}

  /** Whether the field's text comes from the others word by word. */
  shares(window: string, field: string): boolean {
    return this.texts.get(textKey(window, field))?.text.known ?? false;
  }

  /** Somebody typed in a field here; `before` is what stood in it. */
  typed(window: string, field: string, before: string): void {
    const k = textKey(window, field);
    let shown = this.texts.get(k);
    if (!shown) {
      shown = this.show(window, field, before, null);
      this.asked.delete(k);
    }
    // After the app had its turn: it may put the words into its own form.
    if (this.soon.has(k)) return;
    this.soon.add(k);
    this.later(() => {
      this.soon.delete(k);
      const now = this.texts.get(k);
      if (now) this.push(k, now);
    });
  }

  /** The server took what was typed here. */
  taken(k: string, version: number): void {
    const shown = this.texts.get(k);
    if (!shown) return;
    shown.text.taken(version);
    this.push(k, shown);
  }

  /** Somebody else typed. */
  heard(k: string, version: number, splice: Splice, start?: string): void {
    const shown = this.texts.get(k) ?? this.begin(k, version, start);
    if (!shown) return;
    this.whenStanding(shown, () => {
      if (!this.gone(k, shown) && !shown.text.heard(version, splice)) this.say({ t: "whole", k });
    });
  }

  /** The server's whole text (`version` null: it has none). */
  whole(k: string, version: number | null, text: string): void {
    const asked = this.asked.delete(k);
    const shown = this.texts.get(k);
    if (version === null) {
      if (!shown) return;
      shown.text.lost();
      this.push(k, shown);
      return;
    }
    if (shown) {
      this.whenStanding(shown, () => {
        if (this.gone(k, shown)) return;
        shown.text.whole(version, text);
        this.push(k, shown);
      });
      return;
    }
    if (!asked) return;
    // Nobody typed here: the field gets the text as it is.
    const at = this.place(k);
    const now = at && this.fields.read(at.window, at.field);
    if (!at || now === null || now === undefined) return;
    if (now !== text) this.fields.write(at.window, at.field, spliceBetween(now, text));
    this.show(at.window, at.field, text, version);
  }

  /** The line is back: what the server has of the texts here. */
  connected(): void {
    this.asked.clear();
    for (const [k, shown] of this.texts) {
      shown.text.lost();
      if (this.gone(k, shown)) continue;
      this.say({ t: "whole", k });
    }
  }

  /** A window closed: its texts are gone. */
  closed(window: string): void {
    for (const [k, shown] of this.texts) if (shown.window === window) this.texts.delete(k);
  }

  clear(): void {
    this.texts.clear();
    this.asked.clear();
  }

  // A key is `<window>/<field>`; windows have no slash in theirs.
  private place(k: string): { window: string; field: string } | null {
    const slash = k.indexOf("/");
    return slash > 0 ? { window: k.slice(0, slash), field: k.slice(slash + 1) } : null;
  }

  private show(window: string, field: string, start: string, version: number | null): Shown {
    const k = textKey(window, field);
    const shown: Shown = {
      window,
      field,
      waiting: [],
      text: new SharedText(
        () => this.fields.read(window, field) ?? "",
        (splice) => this.fields.write(window, field, splice),
        start,
        version,
      ),
    };
    this.texts.delete(k);
    this.texts.set(k, shown);
    if (this.texts.size > MAX_TEXTS) {
      const oldest = this.texts.keys().next().value;
      if (oldest !== undefined) this.texts.delete(oldest);
    }
    return shown;
  }

  /** The first word of somebody else's about a field here. */
  private begin(k: string, version: number, start: string | undefined): Shown | null {
    const at = this.place(k);
    const now = at && this.fields.read(at.window, at.field);
    // This page does not show the field: the session brings the text.
    if (!at || now === null || now === undefined) return null;
    if (start === undefined || now !== start) {
      if (!this.asked.has(k)) {
        this.asked.add(k);
        this.say({ t: "whole", k });
      }
      return null;
    }
    return this.show(at.window, at.field, start, version - 1);
  }

  /** The field is no longer there (another view of the app): so is its text. */
  private gone(k: string, shown: Shown): boolean {
    if (this.fields.read(shown.window, shown.field) !== null) return false;
    if (this.texts.get(k) === shown) this.texts.delete(k);
    return true;
  }

  private push(k: string, shown: Shown): void {
    if (this.gone(k, shown)) return;
    const word = shown.text.next();
    if (!word) return;
    const { at, del, ins } = word.splice;
    this.say({ t: "text", k, b: word.base, at, del, ins, ...(word.start !== undefined ? { start: word.start } : {}) });
  }

  private whenStanding(shown: Shown, act: () => void): void {
    if (!shown.waiting.length && !this.fields.composing(shown.window, shown.field)) {
      act();
      return;
    }
    shown.waiting.push(act);
  }

  /** The letter stands: what the others typed meanwhile. */
  composed(window: string, field: string): void {
    const shown = this.texts.get(textKey(window, field));
    for (const act of shown?.waiting.splice(0) ?? []) act();
  }
}
