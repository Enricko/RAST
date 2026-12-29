// The texts that several people type at once, one per field: what is typed
// here goes to the others as it is typed, and theirs into the field here,
// with the cursor where it was (see text.ts for how the words are put
// together).

import type { TextOrigin, TextSource } from "../../core/app";
import type { Heard } from "./line";
import { splicesBetween } from "./diff";
import { FILE, type Seen } from "./seen";
import { SharedText, spliceBetween, type Splice, type Step, type TextFile, type TextStart, type TextWord } from "./text";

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
  /** The app emptied the field after its person did something here (it sent what stood in it). */
  emptied?(window: string, field: string): boolean;
}

interface Shown {
  window: string;
  field: string;
  text: SharedText;
  /** The number of the question that is open at the server (0: none). */
  open: number;
  /** It is for the whole text: words wait for the answer. */
  asked: boolean;
  /** The app saved it: over once the server has all that was typed. */
  settles: boolean;
  /** Saves of it that run. The server is asked after them: only then it is known which file these words are in. */
  saves: number;
  /** Words that wait for a letter to stand. */
  waiting: Array<() => void>;
}

/** Texts kept for fields that nobody types in: enough for what is open. */
const MAX_TEXTS = 200;
/** What is typed in longer ones stays here (the server takes 2 million). */
const MAX_LENGTH = 1_500_000;

/** The number of the last question. The server knows a page by its id, which outlives a sign-in: so do these. */
let questions = 0;

export const textKey = (window: string, field: string): string => `${window}/${field}`;

type Says<T extends Heard["t"]> = Extract<Heard, { t: T }>;

/** The server's whole text: a change of the file as of `of`, or that (`saved`). */
interface Whole {
  version: number;
  text: string;
  has: Seen;
  of?: number;
  saved?: boolean;
}

/**
 * A page has one question about a text at the server at a time: words it
 * typed (the answer is `typed`, or the `whole` text when they came too late),
 * or the whole text. Questions have numbers, and an answer to another one than
 * the open one is not looked at: the text began again here since.
 */
export class SharedTexts {
  private readonly texts = new Map<string, Shown>();
  /** Texts that were asked for, by which question: this page shows the field, and somebody typed in it. */
  private readonly asked = new Map<string, number>();
  /** Texts whose changes were given up here, until the server says so to all: what others typed before goes too. */
  private readonly forgetting = new Map<string, number>();

  /** Texts whose words go out in a moment. */
  private readonly soon = new Set<string>();

  constructor(
    /** What the server knows this page by. */
    private readonly page: string,
    private readonly fields: TextFields,
    private readonly line: { readonly connected: boolean; say(word: Record<string, unknown>): void },
    private readonly later: (act: () => void) => void = (act) => void window.setTimeout(act, 0),
  ) {}

  /** Whether the field's text comes from the others word by word. */
  shares(window: string, field: string): boolean {
    return this.texts.get(textKey(window, field))?.text.known ?? false;
  }

  /** Somebody typed in a field here; `before` is what stood in it. */
  typed(window: string, field: string, before: string): void {
    // (Alone, the field keeps it until the line is there.)
    if (!this.line.connected) return;
    const k = textKey(window, field);
    if (!this.texts.has(k)) {
      const source = this.fields.source(window, field);
      this.goesOnAsking(k, this.show(window, field, source ? this.from(source) : { text: before }));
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

  /**
   * Fields the app emptied, as a chat does once the words are sent, are empty
   * for all; the ones it emptied are returned. (What else an app writes into
   * a field by itself it writes on every page.)
   */
  look(): Array<readonly [window: string, field: string]> {
    if (!this.line.connected || !this.fields.emptied) return [];
    const emptied = [...this.texts].filter(([k, { window, field, open, text }]) => {
      if (open || this.soon.has(k) || text.empty || this.fields.source(window, field) || this.fields.composing(window, field)) return false;
      return this.fields.emptied?.(window, field) === true;
    });
    for (const [k, shown] of emptied) this.push(k, shown);
    return emptied.map(([, { window, field }]) => [window, field] as const);
  }

  // ------------------------------------------------ texts an app keeps itself

  /** The text is on this page now: what do the others have of it? */
  shared(window: string, field: string): void {
    const source = this.fields.source(window, field);
    if (!source || !this.line.connected) return;
    const k = textKey(window, field);
    const shown = this.texts.get(k) ?? this.show(window, field, this.from(source));
    if (!shown.text.known && !shown.asked && !shown.open) this.askAgain(k, shown);
  }

  /** What an app's text is a change of: the file, with what it was before, or for a draft what it was then. */
  private from(source: TextSource): TextStart {
    const origin = source.origin?.();
    if (origin) return { text: source.start(), ...origin };
    let seen: Seen = [];
    let text: string | null = null;
    const past: Step[] = [];
    const files: TextFile[] = [];
    for (const file of [...(source.before?.() ?? []), { of: source.of(), text: source.start() }]) {
      if (text !== null && text !== file.text) {
        past.push({ seen, back: splicesBetween(file.text, text) });
        seen = [[FILE, file.of]];
      }
      files.push({ of: file.of, seen });
      text = file.text;
    }
    return { text: source.start(), seen, past, files };
  }

  /** Ask for the whole text; the number of the question. */
  private question(k: string): number {
    questions += 1;
    this.line.say({ t: "whole", k, n: questions });
    return questions;
  }

  /** The answer to what was asked about the field is for this text now. */
  private goesOnAsking(k: string, shown: Shown): void {
    const n = this.asked.get(k);
    if (n === undefined) return;
    this.asked.delete(k);
    shown.asked = true;
    shown.open = n;
  }

  /** Whether the server has all that was typed here (a save must not overtake it). */
  sent(window: string, field: string): boolean {
    const k = textKey(window, field);
    const shown = this.texts.get(k);
    return !this.asked.has(k) && !this.soon.has(k) && (!shown || (shown.text.still && !shown.asked));
  }

  /** The app saves the text as it stands here. The answer is called once that is over, and `settled`. */
  saving(window: string, field: string): () => void {
    const k = textKey(window, field);
    const source = this.fields.source(window, field);
    if (!source) return () => undefined;
    const shown = this.texts.get(k) ?? this.show(window, field, this.from(source));
    if (!this.reaches(shown) || this.tooLong(shown)) shown.text.named();
    shown.saves += 1;
    return () => {
      shown.saves -= 1;
      if (this.texts.get(k) === shown && shown.asked && !shown.open) this.askAgain(k, shown);
    };
  }

  /** The server has the text, or will in a moment. */
  private reaches({ text, asked }: Shown): boolean {
    return this.line.connected && (text.known || text.sending || asked);
  }

  /** The app knows the file anew: it was saved, here or on another page. */
  settled(window: string, field: string): void {
    const k = textKey(window, field);
    const shown = this.texts.get(k);
    const source = this.fields.source(window, field);
    if (!shown || !source) return;
    shown.text.recall(source.start(), source.of());
    // (If the server has nothing of it, the others read the file.)
    if (!this.reaches(shown)) return;
    this.push(k, shown);
    const { version, still } = shown.text;
    shown.settles = !still || shown.asked;
    if (shown.settles || version === null) return;
    // (Somebody typed since: the rest is a change of what was saved.)
    this.line.say({ t: "end", k, v: source.changed() ? 0 : version, of: source.of() });
  }

  /** The app read its file anew, and shows that. */
  fresh(window: string, field: string): void {
    const shown = this.texts.get(textKey(window, field));
    const source = this.fields.source(window, field);
    if (shown && source) {
      shown.text.filed(source.of());
      this.asksNothing(shown);
    }
    // (Somebody may have typed in it already.)
    this.shared(window, field);
  }

  /** The app gives up the changes of its text, for everybody (without a line the others go on with them). */
  dropped(window: string, field: string): void {
    const k = textKey(window, field);
    const shown = this.texts.get(k);
    const source = this.fields.source(window, field);
    this.asked.delete(k);
    if (shown && source) {
      shown.text.back(source.start(), source.of());
      this.asksNothing(shown);
    }
    if (!this.line.connected) return;
    this.forgetting.set(k, (this.forgetting.get(k) ?? 0) + 1);
    this.line.say({ t: "forget", k });
  }

  /** What is asked is about a text that is not the one here any more. */
  private asksNothing(shown: Shown): void {
    shown.open = 0;
    shown.asked = false;
    shown.settles = false;
  }

  /** The app's text goes on under another name: nobody needs this one any more. */
  moved(window: string, field: string): void {
    this.ended(window, field);
    if (this.line.connected) this.line.say({ t: "end", k: textKey(window, field) });
  }

  /** The field of an app's text is gone from this page. */
  ended(window: string, field: string): void {
    const k = textKey(window, field);
    this.asked.delete(k);
    this.texts.delete(k);
  }

  /** Where an app's text comes from, to be kept with a copy of it. */
  origin(window: string, field: string): TextOrigin | null {
    const shown = this.texts.get(textKey(window, field));
    return shown ? shown.text.origin : (this.fields.source(window, field)?.origin?.() ?? null);
  }

  // -------------------------------------------------- what the server says

  /** The server took what was typed here: the answer to question `n`. */
  taken({ k, n, v, has = [] }: Says<"typed">): void {
    const shown = this.texts.get(k);
    if (!shown || shown.open !== n) return;
    shown.open = 0;
    this.whenStanding(shown, () => {
      if (shown.text.taken(v, has)) this.goOn(k, shown);
      else if (this.texts.get(k) === shown) this.askAgain(k, shown);
    });
  }

  /** Somebody saved an app's text: it is a change of that file now. */
  saved({ k, of }: Omit<Says<"saved">, "t">): void {
    const shown = this.texts.get(k);
    if (!shown) return;
    this.whenStanding(shown, () => {
      // (The answer to what is asked says so, too.)
      if (!shown.text.known) return;
      this.based(shown, of);
      this.settleNow(shown);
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
      this.asked.delete(k);
      if (source) shown?.text.back(source.start(), source.of());
      else this.texts.delete(k);
      return;
    }
    // The text goes on from here, for everybody (once an open question is answered).
    if (shown && !shown.open) {
      shown.text.refused();
      this.goOn(k, shown);
    } else if (!shown && !this.asked.has(k)) this.typed(at.window, at.field, "");
  }

  /** Somebody else typed. (`start`: the first of them, in a text that was `of`.) */
  heard({ k, page, n, v, edits, start, of, has = [] }: Omit<Says<"text">, "t" | "p">): void {
    if (this.forgetting.has(k)) return;
    const shown = this.texts.get(k) ?? this.begin(k, v, start);
    if (!shown) return;
    this.whenStanding(shown, () => {
      if (this.gone(k, shown)) return;
      const news = !shown.text.known || start !== undefined;
      const splices = edits.map(({ at, del = 0, ins = "" }) => ({ at, del, ins }));
      if (!shown.text.heard(v, splices, start, [page, n], has)) this.ask(k, shown);
      else if (news && of !== undefined) {
        this.based(shown, of);
        this.settleNow(shown);
      }
    });
  }

  /**
   * The server's whole text (`v` null: it has none), the answer to question
   * `n`. `saved`: it was saved as it is, as `of`. `has`: whose words it has.
   */
  whole({ k, n, v, text = "", of, saved, has = [] }: Omit<Says<"whole">, "t">): void {
    const shown = this.texts.get(k);
    if (!shown) {
      if (this.asked.get(k) !== n) return;
      this.asked.delete(k);
      if (v !== null) this.take(k, v, text, has);
      return;
    }
    if (shown.open !== n) return;
    shown.open = 0;
    this.whenStanding(shown, () => {
      shown.asked = false;
      if (this.gone(k, shown)) return;
      if (v === null) {
        // Nobody has it any more: it begins again.
        shown.text.refused();
        // (Words the server lacks may be in the file already.)
        if (this.fields.source(shown.window, shown.field)?.changed() === false) shown.settles = true;
      } else this.merge(k, shown, { version: v, text, has, of, saved });
      this.goOn(k, shown);
    });
  }

  /** What was typed here goes into the server's text. */
  private merge(k: string, shown: Shown, { version, text, has, of = 0, saved = false }: Whole): void {
    const app = this.fields.source(shown.window, shown.field);
    const changed = app?.changed() ?? true;
    if (app && of < app.of() && shown.text.isAfter(of)) {
      // It is a change of an older file, and what came between is not known
      // here. It begins again with this one, and the others bring their words.
      shown.text.refused();
      shown.settles ||= !changed;
      if (!this.tooLong(shown)) this.tell(k, shown, shown.text.next() ?? shown.text.offer());
      return;
    }
    const before = this.fields.read(shown.window, shown.field);
    const kept = shown.text.whole(version, text, has, of);
    if (saved) shown.text.saved(of);
    this.based(shown, of, kept || !changed ? null : before);
    // It is what was saved here, and the server did not hear so (the line broke).
    if (app && !saved && !app.changed()) shown.settles = true;
  }

  /** The text is a change of the file as of `of` (`instead`: what was here, and gave way to it). */
  private based(shown: Shown, of: number, instead: string | null = null): void {
    const app = this.fields.source(shown.window, shown.field);
    if (!app) return;
    // The app has a later file, and the text all that is in it: the others hear so.
    const later = app.of() > of && (!app.changed() || (instead === null && shown.text.knows(app.of())));
    if (later) shown.settles = true;
    app.taken(later ? app.of() : of, instead);
  }

  /** A text nobody typed in here since the line is there: the field gets it. */
  private take(k: string, version: number, text: string, has: Seen): void {
    const at = this.place(k);
    const now = at && this.fields.read(at.window, at.field);
    if (!at || now === null || now === undefined) return;
    if (now !== text) this.fields.write(at.window, at.field, spliceBetween(now, text));
    this.show(at.window, at.field, { text, version, seen: has });
  }

  /** The line is back: what the server has of the texts here. */
  connected(): void {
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
    for (const kept of [this.texts, this.asked, this.forgetting]) {
      for (const k of kept.keys()) if (this.place(k)?.window === window) kept.delete(k);
    }
  }

  clear(): void {
    for (const kept of [this.texts, this.asked, this.forgetting]) kept.clear();
  }

  // A key is `<window>/<field>`; windows have no slash in theirs.
  private place(k: string): { window: string; field: string } | null {
    const slash = k.indexOf("/");
    return slash > 0 ? { window: k.slice(0, slash), field: k.slice(slash + 1) } : null;
  }

  private show(window: string, field: string, start: TextStart): Shown {
    const k = textKey(window, field);
    const shown: Shown = {
      window,
      field,
      open: 0,
      asked: false,
      settles: false,
      saves: 0,
      waiting: [],
      text: new SharedText(
        {
          page: this.page,
          read: () => this.fields.read(window, field) ?? "",
          write: (splice) => this.fields.write(window, field, splice),
          number: () => (questions += 1),
        },
        start,
      ),
    };
    this.texts.delete(k);
    if (this.texts.size >= MAX_TEXTS) this.makeRoom();
    this.texts.set(k, shown);
    return shown;
  }

  /** The oldest text goes that has nothing the server or the file lacks. */
  private makeRoom(): void {
    for (const [k, { window, field, text, open, waiting }] of this.texts) {
      const idle = !open && !waiting.length && !this.soon.has(k) && text.still && !this.fields.source(window, field)?.changed();
      if (!idle && this.fields.read(window, field) !== null) continue;
      this.texts.delete(k);
      return;
    }
  }

  /** The first word of somebody else's about a field here. */
  private begin(k: string, version: number, start: string | undefined): Shown | null {
    const at = this.place(k);
    const now = at && this.fields.read(at.window, at.field);
    // This page does not show the field: the session brings the text.
    if (!at || now === null || now === undefined) return null;
    const source = this.fields.source(at.window, at.field);
    if (source) return this.show(at.window, at.field, this.from(source));
    if (start === undefined || now !== start) {
      if (!this.asked.has(k)) this.asked.set(k, this.question(k));
      return null;
    }
    const shown = this.show(at.window, at.field, { text: start, version: version - 1 });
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
    shown.open = shown.saves ? 0 : this.question(k);
  }

  /** The page's question was answered: what was typed meanwhile, or saved. */
  private goOn(k: string, shown: Shown): void {
    if (this.texts.get(k) !== shown) return;
    this.push(k, shown);
    const source = this.fields.source(shown.window, shown.field);
    if (!shown.text.known && !shown.text.sending && source?.changed()) this.offer(k, shown);
    this.settleNow(shown);
  }

  private settleNow({ settles, window, field }: Shown): void {
    if (settles) this.settled(window, field);
  }

  /** The others have the text as it was saved: here is what is not. */
  private offer(k: string, shown: Shown): void {
    if (!this.tooLong(shown)) this.tell(k, shown, shown.text.offer());
  }

  private push(k: string, shown: Shown): void {
    if (shown.asked || this.gone(k, shown) || this.tooLong(shown)) return;
    const word = shown.text.next();
    if (word) this.tell(k, shown, word);
  }

  /** Such a text goes on by itself here until it is shorter again. */
  private tooLong(shown: Shown): boolean {
    return (this.fields.read(shown.window, shown.field)?.length ?? 0) > MAX_LENGTH;
  }

  private tell(k: string, shown: Shown, word: TextWord): void {
    const of = word.start === undefined ? undefined : this.fields.source(shown.window, shown.field)?.of();
    shown.open = word.n;
    this.line.say({
      t: "text",
      k,
      n: word.n,
      b: word.base,
      edits: word.edits,
      ...(word.start !== undefined ? { start: word.start } : {}),
      ...(of !== undefined ? { of } : {}),
      ...(word.has ? { has: word.has } : {}),
      ...(word.file ? { file: word.file } : {}),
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
