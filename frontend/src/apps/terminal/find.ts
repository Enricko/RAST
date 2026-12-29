// Finding text in a shell's output: over the lines as they were printed (rows
// the screen wrapped are one line), ignoring case.

/** What the finder needs of xterm's buffer. */
export interface FindCell {
  getChars(): string;
  getWidth(): number;
}
export interface FindRow {
  isWrapped: boolean;
  translateToString(trimRight?: boolean): string;
  getCell(x: number): FindCell | undefined;
}
export interface FindBuffer {
  length: number;
  getLine(row: number): FindRow | undefined;
}

/** Where a match is on the screen, counted in cells. */
export interface Match {
  row: number;
  col: number;
  length: number;
}

/** Most matches counted: more say "999+" and are still walked through. */
export const MOST = 2000;

/** The cell each character of a row begins at, and the row's end: a character may take two. */
function cellsOf(row: FindRow, cols: number): number[] {
  const at: number[] = [];
  for (let x = 0; x < cols; x += 1) {
    const cell = row.getCell(x);
    if (!cell || cell.getWidth() === 0) continue;
    for (let i = 0; i < (cell.getChars().length || 1); i += 1) at.push(x);
  }
  at.push(cols);
  return at;
}

/** Every match from the top to the bottom. */
export function findAll(buffer: FindBuffer, cols: number, text: string): Match[] {
  const wanted = text.toLowerCase();
  const found: Match[] = [];
  if (!wanted || cols <= 0) return found;
  for (let first = 0; first < buffer.length && found.length < MOST; ) {
    const rows: FindRow[] = [];
    let line = "";
    const starts: number[] = [];
    let row = first;
    for (; row < buffer.length; row += 1) {
      const next = buffer.getLine(row);
      if (!next || (row > first && !next.isWrapped)) break;
      starts.push(line.length);
      line += next.translateToString(false);
      rows.push(next);
    }
    const lower = line.toLowerCase();
    // A few letters change their length in lower case: then as they are.
    const hay = lower.length === line.length ? lower : line;
    for (let at = hay.indexOf(wanted); at >= 0 && found.length < MOST; at = hay.indexOf(wanted, at + wanted.length)) {
      const place = (index: number, end: boolean): number => {
        let n = starts.length - 1;
        while (n > 0 && (starts[n]! > index || (end && starts[n] === index))) n -= 1;
        return n * cols + (cellsOf(rows[n]!, cols)[index - starts[n]!] ?? cols);
      };
      const begin = place(at, false);
      const end = place(at + wanted.length, true);
      found.push({ row: first + Math.floor(begin / cols), col: begin % cols, length: Math.max(1, end - begin) });
    }
    first = Math.max(row, first + 1);
  }
  return found;
}

/** The match to begin with: the last one at or above `row` (the bottom of what is seen). */
export function nearest(matches: Match[], row: number): number {
  for (let i = matches.length - 1; i >= 0; i -= 1) if (matches[i]!.row <= row) return i;
  return matches.length ? 0 : -1;
}

/** The next one up (−1) or down (1), round and round. */
export function step(index: number, count: number, by: 1 | -1): number {
  return count ? (index + by + count) % count : -1;
}

/** "3 of 12", counted from the newest like the finder walks. */
export function countText(index: number, count: number): string {
  if (!count) return "Not found";
  return `${count - index} of ${count >= MOST ? `${MOST}+` : count}`;
}
