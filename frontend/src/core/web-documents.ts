// Which of a web app's documents is which of the person's files, and which
// version of it. The app has several documents, each with an id and a name,
// and knows nothing of files: the window hands them over and stores what
// they save (see `web-window.ts`).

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
  /** Its person saved it, or another one of its name: it is saved once more, as itself. */
  again?: boolean;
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

/** An app that has a file open already, and shows no other one after this, brought that one to the front. */
const OPENS_MS = 3_000;
/** An app that has not shown a document after this does not open it. */
const GIVEN_UP_MS = 60_000;
const mayCome = ({ at }: Handed): boolean => Date.now() - at < GIVEN_UP_MS;

/** Which document a save is of. */
export interface Saved {
  /** The app's id of it (undefined: it does not say). */
  id?: unknown;
  /** What the window knows of it. */
  doc?: Doc | undefined;
  /** Not sure: the app has these of that name, or had (`closed`). */
  among?: Doc[];
  closed?: boolean;
}

export class WebDocuments {
  private readonly known = new Map<unknown, Doc>();
  /** Handed to the app and not seen in its list yet, by name, in turn. */
  private readonly handed = new Map<string, Handed[]>();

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
    const maybe = all.some(mayCome) ? all.filter(mayCome) : all;
    // Two files of one name: it is known in a moment which one the app did not open (see `seen`).
    if (new Set(maybe.map(({ doc }) => doc.file)).size > 1) return undefined;
    // The first that comes is the first it was handed: the older version, if in doubt.
    const doc = maybe[0]?.doc;
    if (doc) this.is(id, doc);
    return doc;
  }

  /** The app's list as it is now: what was handed over is found in it, and what was closed is forgotten. */
  seen(list: readonly AppDocument[]): void {
    const open = new Set(list.map((one) => one.id));
    for (const id of this.known.keys()) if (!open.has(id)) this.known.delete(id);
    for (const one of list) this.of(one.id, one.name);
    // One it had open already it only brought to the front.
    let had = false;
    for (const [name, waiting] of this.handed) {
      const isOpen = (doc: Doc): boolean => [...this.known.values()].some((one) => one.file === doc.file && (one.was ?? 0) >= (doc.was ?? 0));
      const left = waiting.filter(({ doc, at }) => Date.now() - at < OPENS_MS || !isOpen(doc));
      if (left.length === waiting.length) continue;
      had = true;
      if (left.length > 0) this.handed.set(name, left);
      else this.handed.delete(name);
    }
    if (had) for (const one of list) this.of(one.id, one.name);
  }

  /**
   * Which document was saved just now as `name`, by the app's list right
   * after it (null: the app does not say). It is the one it was `told` to
   * save, or the one of that name: the person may have another one in front
   * by then, or have closed it. Of two of that name nobody can tell.
   */
  savedOne(list: readonly AppDocument[] | null, name: string, told: unknown = undefined): Saved {
    if (!list) {
      if (told !== undefined) return { id: told, doc: this.known.get(told) };
      const named = this.all().filter((doc) => doc.name === name);
      return named.length === 1 ? { doc: named[0] } : {};
    }
    const named = list.filter((one) => one.name === name);
    const asked = named.find((one) => one.id === told);
    if (asked) {
      // (Another one of that name in front: it may have been that one's turn.)
      const other = named.find((one) => one.active && one !== asked);
      return other ? { among: this.docsOf([asked, other]) } : { id: told, doc: this.of(told, name) };
    }
    const closed = [...this.known].filter(([id, doc]) => doc.name === name && !list.some((one) => one.id === id));
    if (closed.length > 0) {
      const [[id, doc] = []] = closed;
      if (named.length === 0 && closed.length === 1) return { id, doc };
      return { among: [...this.docsOf(named), ...closed.map(([, doc]) => doc)], closed: true };
    }
    const front = list.find((one) => one.active);
    const [one] = named;
    if (named.length > 1) return { among: this.docsOf(named) };
    if (one) return { id: one.id, doc: this.of(one.id, name) };
    // A new one has no name yet, and one may be saved as another kind of file.
    if (list.some((one) => one.id === told)) return { id: told, doc: this.known.get(told) };
    if (!front || (front.name && list.some((one) => !one.name))) return {};
    return { id: front.id, doc: this.of(front.id, front.name) };
  }

  private docsOf(list: readonly AppDocument[]): Doc[] {
    return list.flatMap((one) => this.of(one.id, one.name) ?? []);
  }

  /** All the window knows of. */
  all(): Doc[] {
    return [...this.known.values(), ...[...this.handed.values()].flat().map(({ doc }) => doc)];
  }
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
