// Which of a web app's documents is which of the person's files, and which
// version of it. The app has several documents, each with an id and a name,
// and knows nothing of files: the window hands them over and stores what
// they save (see `web-window.ts`).

import { baseName, parentPath } from "../apps/files/types";
import { cleanFileName } from "./web-bridge";

/** One of the app's open documents, as its list says. */
export interface AppDocument {
  id: unknown;
  /** Its file's name (none: a new document, never saved). */
  name: string | null;
  dirty: boolean;
  active: boolean;
}

/** What the window knows of one of them. */
export interface Doc {
  /** The name the app has for it. */
  name: string;
  /** Its file (null: none yet). */
  file: string | null;
  /**
   * The version of the file (`modifiedAt`) it was read from or saved as
   * last: a save takes the place of that one only. Null: there was no such
   * file. Undefined: not known, a save goes in whatever is there.
   */
  was: number | null | undefined;
  /** The file it came from, which somebody else saved since: `file` is its own. */
  of?: string;
  /** The app takes it as saved, and it is in no file as it is. */
  unsaved?: boolean;
  /** Its next save asks the person where it goes. */
  asks?: boolean;
  /** The version of its file somebody else saved since, and the last one the app was handed for it. */
  newer?: number;
  tried?: number;
  /** Saves whose answer did not come (`sumOf` them): the file may be one of them. */
  sent?: string[];
}

interface Handed {
  doc: Doc;
  at: number;
  /** The documents there were. */
  before: readonly unknown[];
}

/** An app that has not shown a document after this does not open it. */
const GIVEN_UP_MS = 60_000;
const mayCome = ({ at }: Handed): boolean => Date.now() - at < GIVEN_UP_MS;

/** Which document a save is of. */
export interface Saved {
  /** The app's id of it (undefined: it does not say). */
  id?: unknown;
  /** What the window knows of it. */
  doc?: Doc | undefined;
  /** Nobody can tell: it is one of these. */
  among?: { id: unknown; doc: Doc | undefined }[];
}

/** What was known at one moment: the app's list, and which files its documents were. */
export interface Moment {
  known: ReadonlyMap<unknown, Doc>;
  list: readonly AppDocument[];
}

/** The longest file name on a disk, and how much of its folder's name is in it. */
const NAME_BYTES = 255;
const FOLDER_CHARACTERS = 40;

export class WebDocuments {
  private readonly known = new Map<unknown, Doc>();
  /** Handed to the app and not seen in its list yet, by name, in turn. */
  private readonly handed = new Map<string, Handed[]>();
  /** The app's list, as it said it last. */
  private list: readonly AppDocument[] = [];

  /**
   * The name the app gets for the file at `file` (null: none yet), `name` by
   * itself. While another of its documents has that one, its folder stands
   * beside it (`letter (Drafts).docx`): a name is all the app says when it
   * saves, and all its person sees of it there.
   */
  nameFor(name: string, file: string | null): string {
    const isOther = (doc: Doc | undefined): boolean => file === null || doc?.file !== file;
    const open = this.list.filter((one) => isOther(this.known.get(one.id)));
    const others = new Set([...open, ...this.all().filter(isOther)].map((one) => one.name));
    const folder = file === null ? "" : (baseName(parentPath(file)) || "Home").slice(0, FOLDER_CHARACTERS);
    let next = name;
    for (let n = folder ? 1 : 2; others.has(next) && n < 1_000; n += 1) {
      next = cleanFileName(numberedName(name, folder ? `${folder}${n > 1 ? ` ${n}` : ""}` : n));
    }
    return next;
  }

  /**
   * The app is handed `doc`: the next document of its name that is not one
   * of `before` is it (undefined: the app does not list its documents, and
   * goes by the name).
   */
  hand(doc: Doc, before?: readonly AppDocument[]): void {
    // (What did not come for so long, the app did not open.)
    const waiting = before ? (this.handed.get(doc.name) ?? []).filter(mayCome) : [];
    this.handed.set(doc.name, [...waiting, { doc, at: Date.now(), before: (before ?? []).map((one) => one.id) }]);
  }

  /** The app may still show what it was handed as `name`. */
  awaits(name: string): boolean {
    return (this.handed.get(name) ?? []).some(mayCome);
  }

  /** The app's document `id` is `doc` (an app that gives no ids: the one of that name). */
  is(id: unknown, doc: Doc): void {
    if (id === undefined) return this.hand(doc);
    this.known.set(id, doc);
    this.forget(doc);
  }

  /** `doc`, which the app was handed, is no longer waited for: it came, or the app made no document of it. */
  forget(doc: Doc): void {
    const waiting = (this.handed.get(doc.name) ?? []).filter((one) => one.doc !== doc);
    if (waiting.length > 0) this.handed.set(doc.name, waiting);
    else this.handed.delete(doc.name);
  }

  /** What is known of the app's document `id`, called `name`. */
  of(id: unknown, name: string | null = null): Doc | undefined {
    const known = id === undefined ? undefined : this.known.get(id);
    if (known || !name) return known;
    // (One of that name that the window knows is no reason: the app may have two.)
    const waiting = this.handed.get(name) ?? [];
    if (id === undefined) return waiting.at(-1)?.doc;
    const all = waiting.filter(({ before }) => !before.includes(id));
    // The first that comes is the first it was handed: the older version of its file.
    const doc = (all.find(mayCome) ?? all[0])?.doc;
    if (doc) this.is(id, doc);
    return doc;
  }

  /** The app's list as it is now: what was handed over is found in it, and what was closed is forgotten. */
  seen(list: readonly AppDocument[]): void {
    const open = new Set(list.map((one) => one.id));
    for (const id of this.known.keys()) if (!open.has(id)) this.known.delete(id);
    for (const one of list) this.of(one.id, one.name);
    this.list = list;
  }

  /** The window itself brought the document `id` to the front, or closed it (`false`): the app says so in its next list only. */
  moved(id: unknown, name: string | null = null, front = true): void {
    const rest = this.list.filter((one) => one.id !== id);
    if (!front) {
      this.list = rest;
      return;
    }
    const own = this.list.find((one) => one.id === id) ?? { id, name, dirty: false };
    this.list = [...rest.map((one) => ({ ...one, active: false })), { ...own, active: true }];
  }

  /** What is known now (`front`: also which one is in front). */
  now(front = true): Moment {
    return { known: new Map(this.known), list: front ? this.list : this.list.map((one) => ({ ...one, active: false })) };
  }

  /**
   * Which document was saved just now as `name`, by the app's list right
   * after it (null: the app does not say) and what was known `then`. It is
   * the one it was `told` to save, or the one of that name. Of several it is
   * the one that was in front, as long as it is there still or was closed
   * with its save: the person may have gone to another one by now, or have
   * been in one that is closed already.
   */
  savedOne(list: readonly AppDocument[] | null, name: string, told: unknown = undefined, then: Moment = this.now()): Saved {
    if (!list) {
      if (told !== undefined) return { id: told, doc: then.known.get(told) };
      const named = this.all().filter((doc) => doc.name === name);
      return named.length === 1 ? { doc: named[0] } : {};
    }
    const isOpen = (id: unknown): boolean => list.some((one) => one.id === id);
    const docOf = (id: unknown): Doc | undefined => (isOpen(id) ? this.of(id, name) : then.known.get(id));
    const front = list.find((one) => one.active);
    const before = then.list.find((one) => one.active)?.id;
    const open = list.filter((one) => one.name === name).map((one) => one.id);
    const named = [...then.list.map((one) => [one.id, one.name]), ...[...then.known].map(([id, doc]) => [id, doc.name])];
    const closed = [...new Set(named.filter(([id, called]) => called === name && !isOpen(id)).map(([id]) => id))];
    const maybe = [...open, ...closed];
    if (maybe.length > 0) {
      const stayed = closed.includes(before) || (before === front?.id && closed.length === 0) ? before : undefined;
      const sure = [told, stayed].find((id) => id !== undefined && maybe.includes(id));
      if (sure !== undefined) return { id: sure, doc: docOf(sure) };
      // (A new one in front may have that name from now on, and not say so yet.)
      if (maybe.length === 1 && (open.length === 1 || front?.name)) return { id: maybe[0], doc: docOf(maybe[0]) };
      return { among: maybe.map((id) => ({ id, doc: docOf(id) })) };
    }
    // A new one has no name yet, and one may be saved as another kind of file.
    if (told !== undefined && isOpen(told)) return { id: told, doc: then.known.get(told) };
    if (before !== undefined && !isOpen(before)) return { id: before, doc: then.known.get(before) };
    const moved = before !== undefined && before !== front?.id;
    const isOther = front?.name && (stemOf(front.name) !== stemOf(name) || list.some((one) => !one.name));
    if (!front || moved || isOther) return { among: [] };
    return { id: front.id, doc: this.of(front.id, front.name) };
  }

  /** All the window knows of. */
  all(): Doc[] {
    return [...this.known.values(), ...[...this.handed.values()].flat().map(({ doc }) => doc)];
  }
}

const stemOf = (name: string): string => name.replace(/\.[^.]*$/, "");

/** `name (beside).ext`: a name of its own, no longer than a disk takes. */
export function numberedName(name: string, beside: number | string): string {
  const dot = name.lastIndexOf(".");
  const end = ` (${beside})${dot > 0 ? name.slice(dot) : ""}`;
  const stem = [...(dot > 0 ? name.slice(0, dot) : name)];
  const long = (): boolean => new TextEncoder().encode(stem.join("") + end).length > NAME_BYTES;
  while (stem.length > 1 && long()) stem.pop();
  return stem.join("") + end;
}

/** Tells one file's bytes from another's (no secret: a window finds its own save again). */
export function sumOf(data: ArrayBuffer): string {
  const bytes = new Uint8Array(data);
  let [a, b] = [0x811c9dc5, 0x9e3779b9];
  for (let at = 0; at < bytes.length; at += 1) {
    const byte = bytes[at] ?? 0;
    a = Math.imul(a ^ byte, 0x01000193);
    b = Math.imul((b << 5) | (b >>> 27), 0x5bd1e995) ^ byte;
  }
  return `${bytes.length}:${a >>> 0}:${b >>> 0}`;
}
