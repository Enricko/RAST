// The texts that several people type at once, one per field: what is typed
// here goes to the others as it is typed, and theirs into the field here,
// with the cursor where it was (see text.ts for how the words are put
// together).

import type { TextSource } from "../../core/app";
import { SharedText, spliceBetween, type Splice, type TextWord } from "./text";

/** What a page's fields can do for this. */
export interface TextFields {
  /** What stands in a field (null: this page does not show it). */
  read(window: string, field: string): string | null;
  /** Put a splice into the field, as typed by somebody else. */
  write(window: string, field: string, splice: Splice): void;
  /** Somebody composes a letter in the field (Chinese, Japanese): it is left alone until it stands. */
  composing(window: string, field: string): boolean;
  /** The app that keeps the text of a field itself (null: the desktop does). */
  source(window: string, field: string): TextSource | null;
  /** The fields of such texts on this page. */
  sources(): Iterable<readonly [window: string, field: string]>;
}

interface Shown {
  window: string;
  field: string;
  text: SharedText;
  /** The number of the question that is open at the server (0: none). */
  open: number;
  /** It is for the whole text: words wait for the answer. */
  asked: boolean;
  /** The number of the words sent last. */
  n: number;
  /** An app's unsaved text was handed to the server as it is. */
  offered: boolean;
  /** The app saved it: over once the server has all that was typed. */
  settles: boolean;
  /** Words that wait for a letter to stand. */
  waiting: Array<() => void>;
}

/** Texts kept for fields that nobody types in: enough for what is open. */
const MAX_TEXTS = 64;
/** Longer ones are not shared (the server takes 2 million). */
const MAX_LENGTH = 1_500_000;

export const textKey = (window: string, field: string): string => `${window}/${field}`;

/**
 * A page has one question about a text at the server at a time: words it
 * typed (the answer is `typed`, or the `whole` text when they came too late),
 * or the whole text. Questions have numbers, and an answer to another one than
 * the open one is not looked at: the text began again here since.
 */
export class SharedTexts {
  private readonly texts = new Map<string, Shown>();
  /**
   * Texts that were asked for: this page shows the field, and somebody typed
   * in it. (`clean`: an app's text had no changes here that the others do not
   * know of.)
   */
  private readonly asked = new Map<string, { n: number; clean: boolean }>();
  /** Apps' texts that were as the others have them while the line was there. */
  private readonly agreed = new Set<string>();
  /** Texts whose changes were given up here, until the server says so to all: what others typed before goes too. */
  private readonly forgetting = new Map<string, number>();

  /** Texts whose words go out in a moment. */
  private readonly soon = new Set<string>();
  /** The last question's number. */
  private questions = 0;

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
    if (!this.texts.has(k)) {
      const source = this.fields.source(window, field);
      // What the others have of it is on its way: these words go into that.
      if (source && this.asked.has(k)) return;
      const shown = this.show(window, field, source?.start() ?? before, null);
      this.goesOnAsking(k, shown);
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

  // ------------------------------------------------ texts an app keeps itself

  /** The text is on this page now: what do the others have of it? */
  shared(window: string, field: string): void {
    const k = textKey(window, field);
    if (!this.texts.has(k)) this.wonder(k, window, field);
  }

  private wonder(k: string, window: string, field: string): void {
    if (this.asked.has(k)) return;
    this.asked.set(k, { n: this.question(k), clean: this.agreed.has(k) || !this.fields.source(window, field)?.changed() });
  }

  /** Ask for the whole text; the number of the question. */
  private question(k: string): number {
    this.questions += 1;
    this.say({ t: "whole", k, n: this.questions });
    return this.questions;
  }

  /** The answer to what was asked about the field is for this text now. */
  private goesOnAsking(k: string, shown: Shown): void {
    const asked = this.asked.get(k);
    if (!asked) return;
    this.asked.delete(k);
    shown.asked = true;
    shown.open = asked.n;
  }

  /** Whether the server has all that was typed here (a save must not overtake it). */
  sent(window: string, field: string): boolean {
    const k = textKey(window, field);
    const shown = this.texts.get(k);
    return !this.asked.has(k) && !this.soon.has(k) && (!shown || (shown.text.still && !shown.asked));
  }

  /** The app saved the text. */
  settled(window: string, field: string): void {
    const k = textKey(window, field);
    const shown = this.texts.get(k);
    const source = this.fields.source(window, field);
    if (!shown || !source) return;
    if (!shown.text.known && !shown.text.sending && !shown.asked) {
      // The server has heard nothing of it yet: the others read the file.
      this.texts.delete(k);
      return;
    }
    this.push(k, shown);
    const { version, still } = shown.text;
    shown.settles = !still || shown.asked;
    if (shown.settles || version === null) return;
    // (Somebody typed since: the rest is a change of what was saved.)
    this.say({ t: "end", k, v: source.changed() ? 0 : version, of: source.of() });
  }

  /** The app reads its text anew: what was shared is no longer it. */
  fresh(window: string, field: string): void {
    this.texts.delete(textKey(window, field));
  }

  /** The app gives up the changes of its text, for everybody. */
  dropped(window: string, field: string): void {
    const k = textKey(window, field);
    this.ended(window, field);
    this.forgetting.set(k, (this.forgetting.get(k) ?? 0) + 1);
    this.say({ t: "forget", k });
  }

  /** The app's text goes on under another name: nobody needs this one any more. */
  moved(window: string, field: string): void {
    this.ended(window, field);
    this.say({ t: "end", k: textKey(window, field) });
  }

  /** The field of an app's text is gone from this page. */
  ended(window: string, field: string): void {
    const k = textKey(window, field);
    this.asked.delete(k);
    this.agreed.delete(k);
    this.texts.delete(k);
  }

  // -------------------------------------------------- what the server says

  /** The server took what was typed here: the answer to question `n`. */
  taken(k: string, n: number, version: number): void {
    const shown = this.texts.get(k);
    if (!shown || shown.open !== n) return;
    shown.open = 0;
    this.whenStanding(shown, () => {
      shown.offered = false;
      if (shown.text.taken(version)) this.goOn(k, shown);
      else if (this.texts.get(k) === shown) this.askAgain(k, shown);
    });
  }

  /** Somebody gave up the changes of an app's text, for everybody (`here`: on this page). */
  forgotten(k: string, here: boolean): void {
    if (here) {
      const more = (this.forgetting.get(k) ?? 1) - 1;
      if (more > 0) this.forgetting.set(k, more);
      else this.forgetting.delete(k);
      return;
    }
    const at = this.place(k);
    const source = at && this.fields.source(at.window, at.field);
    const shown = this.texts.get(k);
    // Words that are on their way came after that: they stay.
    const typing = this.soon.has(k) || shown?.text.sending;
    if (!at || !source || (!typing && source.givenUp())) {
      this.texts.delete(k);
      this.asked.delete(k);
      return;
    }
    // The text goes on from here, for everybody (once an open question is answered).
    if (shown && !shown.open) {
      shown.text.refused();
      this.goOn(k, shown);
    } else if (!shown && !this.asked.has(k)) this.typed(at.window, at.field, "");
  }

  /** Somebody else typed. (`start`: the first of them, in a text that was `of`.) */
  heard(k: string, version: number, splice: Splice, start?: string, of?: number): void {
    if (this.forgetting.has(k)) return;
    const shown = this.texts.get(k) ?? this.begin(k, version, start);
    if (!shown) return;
    this.whenStanding(shown, () => {
      if (this.gone(k, shown)) return;
      const news = !shown.text.known || start !== undefined;
      if (!shown.text.heard(version, splice, start)) this.ask(k, shown);
      else if (news) this.fields.source(shown.window, shown.field)?.taken(of ?? 0, null);
    });
  }

  /**
   * The server's whole text (`version` null: it has none), the answer to
   * question `n`. `saved`: it was saved as it is, as `of`. `has`: the number of
   * this page's last words that are in it.
   */
  whole(k: string, n: number, version: number | null, text: string, of?: number, saved?: boolean, has?: number | null): void {
    const shown = this.texts.get(k);
    const at = this.place(k);
    const source = at && this.fields.source(at.window, at.field);
    // The app has a later one than the one that was saved there.
    if (saved && source && (of ?? 0) < source.of()) version = null;
    if (!shown) {
      const asked = this.asked.get(k);
      if (asked?.n !== n) return;
      this.asked.delete(k);
      this.take(k, version, text, of, asked.clean);
      return;
    }
    if (shown.open !== n) return;
    shown.open = 0;
    this.whenStanding(shown, () => {
      shown.asked = false;
      if (this.gone(k, shown)) return;
      if (version === null) {
        // The text was settled, or nobody has it any more: it begins again.
        shown.offered = false;
        shown.text.refused();
      } else if (shown.offered && has !== shown.n) {
        // Somebody else handed theirs in first.
        this.texts.delete(k);
        this.take(k, version, text, of);
        return;
      } else {
        shown.offered = false;
        shown.text.whole(version, text, has === shown.n);
        const app = this.fields.source(shown.window, shown.field);
        app?.taken(of ?? 0, null);
        // It is what was saved here, and the server did not hear so (the line broke).
        if (app && !saved && !app.changed() && app.of() >= (of ?? 0)) shown.settles = true;
      }
      this.goOn(k, shown);
    });
  }

  /** A text nobody typed in here: the field gets it as it is, and an app's unsaved one goes to the others. */
  private take(k: string, version: number | null, text: string, of: number | undefined, clean = false): void {
    const at = this.place(k);
    const now = at && this.fields.read(at.window, at.field);
    if (!at || now === null || now === undefined) return;
    const source = this.fields.source(at.window, at.field);
    if (source) this.agreed.add(k);
    if (version === null) {
      if (!source?.changed()) return;
      if (clean) this.push(k, this.show(at.window, at.field, source.start(), null));
      else this.offer(k, this.show(at.window, at.field, now, null));
      return;
    }
    if (clean && source?.changed()) {
      // Typed here while the answer was on its way: that goes into it.
      const shown = this.show(at.window, at.field, source.start(), null);
      shown.text.whole(version, text);
      source.taken(of ?? 0, null);
      this.goOn(k, shown);
      return;
    }
    const instead = now !== text && source?.changed() ? now : null;
    if (now !== text) this.fields.write(at.window, at.field, spliceBetween(now, text));
    this.show(at.window, at.field, text, version);
    source?.taken(of ?? 0, instead);
  }

  /** The line is back: what the server has of the texts here. */
  connected(): void {
    for (const [k, { clean }] of this.asked) if (clean) this.agreed.add(k);
    this.asked.clear();
    this.forgetting.clear();
    for (const [k, shown] of this.texts) {
      shown.text.lost();
      if (!this.gone(k, shown)) this.askAgain(k, shown);
    }
    for (const [window, field] of this.fields.sources()) this.shared(window, field);
  }

  /** A window closed: its texts are gone. */
  closed(window: string): void {
    for (const kept of [this.texts, this.asked, this.agreed, this.forgetting]) {
      for (const k of kept.keys()) if (this.place(k)?.window === window) kept.delete(k);
    }
  }

  clear(): void {
    for (const kept of [this.texts, this.asked, this.agreed, this.forgetting]) kept.clear();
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
      open: 0,
      asked: false,
      n: 0,
      offered: false,
      settles: false,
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
      this.wonder(k, at.window, at.field);
      return null;
    }
    const shown = this.show(at.window, at.field, start, version - 1);
    this.goesOnAsking(k, shown);
    return shown;
  }

  /** The field is no longer there (another view of the app): so is its text. */
  private gone(k: string, shown: Shown): boolean {
    if (this.fields.read(shown.window, shown.field) !== null) return false;
    if (this.texts.get(k) === shown) this.texts.delete(k);
    return true;
  }

  /** The whole text, unless words are on their way: their answer brings it. */
  private ask(k: string, shown: Shown): void {
    if (!shown.asked && !shown.text.sending) this.askAgain(k, shown);
  }

  private askAgain(k: string, shown: Shown): void {
    shown.asked = true;
    shown.open = this.question(k);
  }

  /** The page's question was answered: what was typed meanwhile, or saved. */
  private goOn(k: string, shown: Shown): void {
    if (this.texts.get(k) !== shown) return;
    this.push(k, shown);
    const source = this.fields.source(shown.window, shown.field);
    if (!shown.text.known && !shown.text.sending && source?.changed()) this.offer(k, shown);
    if (shown.settles) this.settled(shown.window, shown.field);
  }

  /** The others have the text as it was saved: here is what is not. */
  private offer(k: string, shown: Shown): void {
    shown.offered = true;
    this.tell(k, shown, shown.text.offer());
  }

  private push(k: string, shown: Shown): void {
    if (shown.asked || this.gone(k, shown)) return;
    const word = shown.text.next();
    if (word) this.tell(k, shown, word);
  }

  private tell(k: string, shown: Shown, word: TextWord): void {
    if ((this.fields.read(shown.window, shown.field)?.length ?? 0) > MAX_LENGTH) {
      this.texts.delete(k);
      return;
    }
    const { at, del, ins } = word.splice;
    const of = word.start === undefined ? undefined : this.fields.source(shown.window, shown.field)?.of();
    shown.open = shown.n = this.questions += 1;
    this.say({
      t: "text",
      k,
      n: shown.n,
      b: word.base,
      at,
      del,
      ins,
      ...(word.start !== undefined ? { start: word.start } : {}),
      ...(of !== undefined ? { of } : {}),
    });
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
