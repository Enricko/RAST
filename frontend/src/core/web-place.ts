// Where a person is in a web app's document: kept while the window reads the
// document again because somebody else saved it. WordCraft says what is
// selected, how high its caret stands on the screen and the zoom; PdfCraft
// says which pages are on the screen. Both scroll with `ui.wheel`.

/** One request to the app's page command API. */
export type AskApp = (method: string, params: Record<string, unknown>) => Promise<unknown>;

/** A person's place, to bring them back to in the document as it was read again. */
export interface AppPlace {
  /** Said right behind the document, so that already its first picture shows about the place. */
  near(): Promise<unknown>;
  /** Exactly there, once the document is open. */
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

/**
 * Where lines were added or taken: the first line that is another one now,
 * and how many more there are.
 */
export function moved(before: readonly string[], after: readonly string[]): { from: number; by: number } {
  let from = 0;
  while (from < before.length && from < after.length && before[from] === after[from]) from += 1;
  return { from, by: after.length - before.length };
}

/** Where the paragraph `index` may be now, the likeliest first. */
export function candidates(index: number, change: { from: number; by: number }): number[] {
  const shifted = Math.max(0, index + change.by);
  const list = index < change.from ? [index, shifted] : [shifted, index];
  return [...new Set(list)];
}

/** A person's place in WordCraft. */
export async function placeInWord(ask: AskApp): Promise<AppPlace> {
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
  const near = async (): Promise<unknown> =>
    Promise.all([
      Math.abs(scale - 1) > 0.001 ? run("view.zoom", { value: Math.round(scale * 100) }) : null,
      anchor && focus ? run("select.range", { anchor, focus }) : null,
    ]);
  const exact = async (): Promise<void> => {
    if (!anchor || !focus) return;
    // The paragraph the caret was in may stand further down or up now.
    const change = moved(before, await lines());
    const now = async (spot: Spot, text: string | null): Promise<Spot> => {
      const [first = 0, ...rest] = spot.path;
      for (const index of candidates(first, change)) {
        const path = [index, ...rest];
        if (text !== null && (await paragraph(path)) === text) return { ...spot, path };
      }
      return spot;
    };
    const there = [await now(anchor, words[0] ?? null), await now(focus, words[1] ?? null)];
    if (JSON.stringify(there) !== JSON.stringify(ends)) await run("select.range", { anchor: there[0], focus: there[1] });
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
    if (last !== null && Math.abs(caret - last) > NEAR) await wheel(ask, middle, caret - last);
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
export async function placeInPdf(ask: AskApp): Promise<AppPlace> {
  const at = pageOn(await ask("ui.state", {}));
  const exact = async (): Promise<void> => {
    if (!at) return;
    for (let look = 0; look < LOOKS; look += 1) {
      const now = pageOn(await ask("ui.state", {}), at.page);
      if (!now) return;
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
