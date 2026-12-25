// Addresses in a terminal open with a click, as links elsewhere in RAST do
// (links.ts): the ones a program marks as links (OSC 8), whose text may be
// anything, and the ones it prints.

import type { IBufferCellPosition, ILink, Terminal } from "@xterm/xterm";
import { openAddress } from "./links";
import { detectPlatform } from "./os-key";

/** Rows an address may go on for, before and after the one that is looked at. */
const ROWS = 20;

/** The addresses in a text, and where each begins. */
export function addressesIn(text: string): { at: number; url: string }[] {
  const found: { at: number; url: string }[] = [];
  // (Lines that programs draw around text end one, too.)
  for (const match of text.matchAll(/\bhttps?:\/\/[^\s<>"'`|\\^{}\p{C}\u2500-\u259f]+/giu)) {
    // What ends a sentence is no part of it, nor is a bracket opened before it.
    let url = match[0];
    for (let before = ""; before !== url; ) {
      before = url;
      url = url.replace(/[.,;:!?]+$/, "");
      const [open, close] = url.endsWith(")") ? ["(", ")"] : url.endsWith("]") ? ["[", "]"] : ["", ""];
      if (close && url.split(open).length < url.split(close).length) url = url.slice(0, -1);
    }
    if (isWhole(url)) found.push({ at: match.index, url });
  }
  return found;
}

function isWhole(url: string): boolean {
  try {
    return new URL(url).hostname !== "";
  } catch {
    return false;
  }
}

/** Make the addresses in a terminal links. */
export function followTerminalLinks(term: Terminal): void {
  const mac = detectPlatform() === "mac";
  const activate = (event: MouseEvent, url: string): void => {
    // (Ctrl+click is a Mac's other button; text marked by dragging stays marked.)
    if (event.button !== 0 || (mac && event.ctrlKey) || term.hasSelection()) return;
    openAddress(url, event.metaKey || event.ctrlKey || event.shiftKey);
  };
  // Where it leads shows while the pointer is on it.
  const say = (url: string): void => {
    if (term.element) term.element.title = url;
  };
  const hover = (_event: MouseEvent, url: string): void => say(url);
  const leave = (): void => say("");
  term.options.linkHandler = { activate, hover, leave };
  term.registerLinkProvider({
    provideLinks(row, answer) {
      const { active } = term.buffer;
      let from = row - 1;
      let to = row;
      while (active.getLine(from)?.isWrapped && row - from < ROWS) from--;
      while (active.getLine(to)?.isWrapped && to - row < ROWS) to++;
      // Columns are cells: a wide letter takes two of them.
      const cells: IBufferCellPosition[] = [];
      let text = "";
      for (let y = from; y < to; y++) {
        const line = active.getLine(y);
        for (let x = 0; line && x < term.cols; x++) {
          const cell = line.getCell(x);
          if (!cell || cell.getWidth() === 0) continue;
          const letters = cell.getChars() || " ";
          for (let i = 0; i < letters.length; i++) cells.push({ x: x + 1, y: y + 1 });
          text += letters;
        }
      }
      const links = addressesIn(text).map(({ at, url }): ILink => ({
        text: url,
        range: { start: cells[at]!, end: cells[at + url.length - 1]! },
        activate,
        hover,
        leave,
      }));
      answer(links.length ? links : undefined);
    },
  });
}
