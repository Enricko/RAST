// What a program in a terminal copies (OSC 52: `ESC ] 52 ; c ; <base64>`).
// Programs that take the mouse copy this way: Claude Code's full-screen view
// when a selection ends, tmux, vim. xterm leaves it to its page, and VS Code
// in a browser keeps it in its own memory, so the computer's clipboard never
// had it.
//
// Only writing is taken up. A program that asks what is on the clipboard
// gets no answer here, and one may copy only soon after the person pressed a
// key or used the mouse: printing a file does not replace their clipboard.

/** The part of xterm's Terminal this needs (VS Code has an xterm of its own). */
export interface CopyingTerminal {
  parser: { registerOscHandler(ident: number, callback: (data: string) => boolean | Promise<boolean>): unknown };
}

const COPY = 52;
/** How long after a key or a click a program may copy: its answer comes over the network. */
const SOON_MS = 10_000;

/** The text of an OSC 52 for the clipboard; null for anything else (a question, X11's primary selection, no text). */
export function copiedText(data: string): string | null {
  const at = data.indexOf(";");
  if (at < 0) return null;
  const where = data.slice(0, at);
  const what = data.slice(at + 1);
  if ((where && !where.includes("c")) || !what || what === "?") return null;
  try {
    return new TextDecoder().decode(Uint8Array.from(atob(what), (c) => c.charCodeAt(0))) || null;
  } catch {
    return null;
  }
}

/** Puts what programs copy in one or more terminals on the clipboard. */
export class TerminalCopies {
  private acted = Number.NEGATIVE_INFINITY;
  private readonly taken = new WeakSet<CopyingTerminal>();

  constructor(
    /** Put it on the clipboard: false when the browser refuses. */
    private readonly write: (text: string) => Promise<boolean>,
    private readonly refused: () => void,
    private readonly now: () => number = () => performance.now(),
  ) {}

  /** The person pressed a key or used the mouse. */
  act(): void {
    this.acted = this.now();
  }

  /** Take up what programs in this terminal copy (once for each terminal). */
  take(terminal: CopyingTerminal): void {
    if (this.taken.has(terminal)) return;
    this.taken.add(terminal);
    // The last one to register is asked first: before VS Code's own.
    terminal.parser.registerOscHandler(COPY, (data) => {
      const text = copiedText(data);
      if (text === null || this.now() - this.acted > SOON_MS) return false;
      void this.write(text).then((done) => {
        if (!done) this.refused();
      });
      return true;
    });
  }
}
