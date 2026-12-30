// Where a person is in a web app's document: kept while the window reads the
// document again because somebody else saved it. WordCraft says what is
// selected, how high its caret stands on the screen and the zoom; PdfCraft
// says which pages are on the screen. Both scroll with `ui.wheel`.

/** One request to the app's page command API. */
export type AskApp = (method: string, params: Record<string, unknown>) => Promise<unknown>;

/**
 * A person's place, to bring them back to in the document as it was read
 * again. It is given with `quiet`, which says whether they have left the
 * page alone since: when they have not, nothing moves under their hands.
 */
export interface AppPlace {
  /**
   * Said right behind the document, so that already its first picture shows
   * about the place; then the caret goes into the words it was in.
   */
  near(): Promise<unknown>;
  /** What was on the screen is there again, once the document is the one shown. */
  exact(): Promise<void>;
}

/** Closer than this is the same place (px). */
const NEAR = 2;
/** How often the app is asked where it is until it stands still, and how long between. */
const LOOKS = 6;
const LOOK_MS = 50;

const wait = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));
const record = (value: unknown): Record<string, unknown> => (typeof value === "object" && value !== null ? (value as Record<string, unknown>) : {});
const numbers = (value: unknown): number[] => (Array.isArray(value) && value.every((part) => typeof part === "number") ? value : []);
const number = (value: unknown): number | null => (typeof value === "number" && Number.isFinite(value) ? value : null);

/** A position in WordCraft: the way to its paragraph and how far in it. */
interface Spot {
  off: number;
  path: number[];
  story: string;
}

function spotOf(value: unknown): Spot | null {
  const { off, path, story } = record(value);
  if (typeof off !== "number" || typeof story !== "string" || !Array.isArray(path) || !path.every((step) => typeof step === "number")) return null;
  return { off, path: path as number[], story };
}

/** How many places a paragraph is looked for at. */
const PLACES = 8;

/**
 * Where the paragraph `index`, with the words `text`, may be once the
 * document has the lines `after` instead of `before`: the likeliest place
 * first. (Paragraphs are counted, not lines: a table is one of them. So the
 * lines say how far they moved, not where they are.)
 */
export function candidates(index: number, text: string | null, before: readonly string[], after: readonly string[]): number[] {
  const by = after.length - before.length;
  let head = 0;
  while (head < before.length && head < after.length && before[head] === after[head]) head += 1;
  let tail = 0;
  while (tail < before.length - head && tail < after.length - head && before[before.length - 1 - tail] === after[after.length - 1 - tail]) tail += 1;
  const linesOf = (lines: readonly string[]): number[] => lines.flatMap((line, at) => (line === text ? [at] : []));
  const nearest = linesOf(before).sort((a, b) => Math.abs(a - index) - Math.abs(b - index))[0];
  const line = nearest ?? index;
  // Above all that changed, or below it.
  const sure = line < head ? [0] : line >= before.length - tail ? [by] : [];
  const found = linesOf(after)
    .map((at) => at - line)
    .sort((a, b) => Math.abs(a) - Math.abs(b) || Math.abs(a - by) - Math.abs(b - by));
  return [...new Set([...sure, ...found.slice(0, PLACES), 0, by].map((shift) => Math.max(0, index + shift)))];
}

/** A person's place in WordCraft. */
export async function placeInWord(ask: AskApp, quiet: () => boolean = () => true): Promise<AppPlace> {
  const run = (command: string, params: Record<string, unknown> = {}): Promise<unknown> => ask("engine.execute", { command, params });
  const lines = async (): Promise<string[]> => String(record(await run("document.text")).text ?? "").split("\n");
  const paragraph = (path: number[]): Promise<string | null> =>
    run("document.paragraph", { path }).then(
      (answer) => {
        const { text } = record(record(answer).paragraph);
        return typeof text === "string" ? text : null;
      },
      () => null,
    );
  const height = async (): Promise<number | null> => number(record(record(await ask("ui.inspect", {})).caret).y);

  const selected = record(await run("document.selection"));
  const ends = [spotOf(selected.anchor), spotOf(selected.focus)];
  const before = await lines();
  const ui = record(await ask("ui.inspect", {}));
  const caret = number(record(ui.caret).y);
  const scale = number(ui.scale) ?? 1;
  const [left = 0, top = 0, width = 400, tall = 400] = numbers(ui.canvasRect);
  const middle = { x: left + width / 2, y: top + tall / 2 };
  const words = await Promise.all(ends.map((spot) => (spot?.story === "body" ? paragraph(spot.path) : null)));

  const [anchor, focus] = ends;
  /** Where the words of `spot` are now (null: they are others now). */
  const found = async (spot: Spot, text: string | null, after: readonly string[]): Promise<Spot | null> => {
    const [first = 0, ...rest] = spot.path;
    const paths = candidates(first, text, before, after).map((index) => [index, ...rest]);
    const texts = await Promise.all(paths.map(paragraph));
    const path = text === null ? undefined : paths.find((_, index) => texts[index] === text);
    return path ? { ...spot, path } : null;
  };
  let moving: Promise<unknown> = Promise.resolve();
  const near = (): Promise<unknown> => {
    moving = (async () => {
      if (Math.abs(scale - 1) > 0.001) void run("view.zoom", { value: Math.round(scale * 100) }).catch(() => undefined);
      if (!anchor || !focus) return;
      // A caret alone: what is selected at the old place may be other words now, which the next key would replace.
      void run("select.range", { anchor: focus, focus }).catch(() => undefined);
      // The paragraph it was in may stand further down or up now.
      const after = await lines();
      const [from, to] = await Promise.all([found(anchor, words[0] ?? null, after), found(focus, words[1] ?? null, after)]);
      const [is, was] = [JSON.stringify([from ?? to, to]), JSON.stringify([focus, focus])];
      if (to && is !== was && quiet()) await run("select.range", { anchor: from ?? to, focus: to });
    })();
    return moving;
  };
  const exact = async (): Promise<void> => {
    await moving.catch(() => undefined);
    if (caret === null) return;
    // What was on the screen is there again, as far from the caret as before.
    let last: number | null = null;
    for (let look = 0; look < LOOKS; look += 1) {
      await wait(LOOK_MS);
      const y = await height();
      if (y === null) return;
      if (y === last) break;
      last = y;
    }
    if (last !== null && Math.abs(caret - last) > NEAR && quiet()) await wheel(ask, middle, caret - last);
  };
  return { near, exact };
}

/** The first page on PdfCraft's screen, and how high it stands. */
interface PageSpot {
  page: number;
  top: number;
  height: number;
  /** The middle of what shows the pages. */
  middle: { x: number; y: number };
}

function pageOn(state: unknown, page?: number): PageSpot | null {
  const active = record(record(state).active);
  const shown = Array.isArray(active.pages_on_screen) ? active.pages_on_screen.map(record) : [];
  const at = shown.find((entry) => page === undefined || entry.page === page) ?? (page === undefined ? undefined : shown[0]);
  const [, top, , bottom] = numbers(at?.rect);
  if (!at || typeof at.page !== "number" || top === undefined || bottom === undefined) return null;
  const [x0 = 0, y0 = 0, x1 = 400, y1 = 400] = numbers(active.viewport);
  return { page: at.page, top, height: bottom - top, middle: { x: (x0 + x1) / 2, y: (y0 + y1) / 2 } };
}

/** A person's place in PdfCraft. */
export async function placeInPdf(ask: AskApp, quiet: () => boolean = () => true): Promise<AppPlace> {
  const at = pageOn(await ask("ui.state", {}));
  const exact = async (): Promise<void> => {
    if (!at) return;
    for (let look = 0; look < LOOKS; look += 1) {
      const now = pageOn(await ask("ui.state", {}), at.page);
      if (!now || !quiet()) return;
      // On another page: about as many pages on as it is away.
      const by = at.top - now.top - (at.page - now.page) * now.height;
      if (Math.abs(by) <= NEAR) return;
      await wheel(ask, now.middle, by);
      await wait(LOOK_MS);
    }
  };
  // (It opens the document behind the one in front.)
  return { near: () => Promise.resolve(), exact };
}

/** Scroll by `dy` pixels: what is shown goes down with more than 0. */
async function wheel(ask: AskApp, at: { x: number; y: number }, dy: number): Promise<void> {
  await ask("ui.wheel", { ...at, dy });
}
