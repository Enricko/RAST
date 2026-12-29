// Undo in a text that others type in too: a browser forgets its own steps
// when words come in that were not typed in the field. These are kept by
// what they changed, and moved over what the others typed since, so undoing
// takes back one's own words and leaves theirs.

import { applySplice, changesNothing, over, type Splice } from "../shell/together/text";

/** Keys within this long of each other are one step. */
const PAUSE_MS = 900;
const MAX_STEPS = 200;

interface Step {
  /** What takes it back, one after the other (several: others typed inside it). */
  back: Splice[];
  at: number;
}

/** What takes `splice` back, which was made in `text`. */
function inverse(text: string, splice: Splice): Splice {
  return { at: splice.at, del: splice.ins.length, ins: text.slice(splice.at, splice.at + splice.del) };
}

/** `back` and what somebody else typed, each moved over the other. */
function past(back: Splice, theirs: Splice): { back: Splice[]; theirs: Splice } {
  const end = back.at + back.del;
  const theirEnd = theirs.at + theirs.del;
  if (back.del > 0 && theirs.ins !== "" && back.at <= theirs.at && theirEnd <= end) {
    // They typed inside the words that go: those before and after theirs go.
    const after = { at: theirs.at + theirs.ins.length, del: end - theirEnd, ins: "" };
    const before = { at: back.at, del: theirs.at - back.at, ins: back.ins };
    return {
      back: [after, before].filter((splice) => !changesNothing(splice)),
      theirs: { at: back.at + back.ins.length, del: 0, ins: theirs.ins },
    };
  }
  const moved = over(back, theirs, false);
  return { back: changesNothing(moved) ? [] : [moved], theirs: over(theirs, back, true) };
}

export class UndoSteps {
  private undos: Step[] = [];
  private redos: Step[] = [];

  constructor(private readonly now: () => number = () => Date.now()) {}

  /** Typed here, in `text`. */
  mine(text: string, splice: Splice): void {
    if (changesNothing(splice)) return;
    this.redos = [];
    const back = inverse(text, splice);
    const last = this.undos.at(-1);
    const at = this.now();
    if (last?.back.length === 1 && at - last.at < PAUSE_MS) {
      const joined = this.join(last.back[0] as Splice, splice, back);
      if (joined) {
        last.back = [joined];
        last.at = at;
        return;
      }
    }
    this.undos.push({ back: [back], at });
    if (this.undos.length > MAX_STEPS) this.undos.shift();
  }

  /** Typed by somebody else, in the text as it stands here. */
  theirs(splice: Splice): void {
    if (changesNothing(splice)) return;
    this.undos = this.moved(this.undos, splice);
    this.redos = this.moved(this.redos, splice);
  }

  /** What takes the last step back in `text`, one after the other (null: nothing is left). */
  undo(text: string): Splice[] | null {
    return this.take(this.undos, this.redos, text);
  }

  redo(text: string): Splice[] | null {
    return this.take(this.redos, this.undos, text);
  }

  clear(): void {
    this.undos = [];
    this.redos = [];
  }

  private take(from: Step[], to: Step[], text: string): Splice[] | null {
    for (let step = from.pop(); step; step = from.pop()) {
      // Somebody else took these words out already.
      if (step.back.length === 0) continue;
      const again: Splice[] = [];
      let now = text;
      for (const splice of step.back) {
        again.unshift(inverse(now, splice));
        now = applySplice(now, splice);
      }
      to.push({ back: again, at: 0 });
      return step.back;
    }
    return null;
  }

  /**
   * One step with the last one: typing on, or deleting on with Backspace or
   * Delete. (`next` was typed after `last`; `back` takes it back.)
   */
  private join(last: Splice, next: Splice, back: Splice): Splice | null {
    const typesOn = next.del === 0 && last.at + last.del === next.at && !next.ins.includes("\n");
    if (typesOn && last.del > 0) return { ...last, del: last.del + next.ins.length };
    if (next.ins !== "" || last.del > 0) return null;
    if (next.at + next.del === last.at) return { at: next.at, del: 0, ins: back.ins + last.ins };
    return next.at === last.at ? { at: last.at, del: 0, ins: last.ins + back.ins } : null;
  }

  /** The newest step stands for the text as it is, each one before for the text it leaves. */
  private moved(steps: Step[], splice: Splice): Step[] {
    let theirs = splice;
    const kept: Step[] = [];
    for (const step of [...steps].reverse()) {
      const back: Splice[] = [];
      for (const one of step.back) {
        const next = past(one, theirs);
        back.push(...next.back);
        theirs = next.theirs;
      }
      kept.push({ ...step, back });
    }
    return kept.reverse();
  }
}
