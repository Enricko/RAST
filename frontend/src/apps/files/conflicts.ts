// What to do about names that are taken: the question before a copy or a move
// and after a restore that ran into one.

import type { AppContext } from "../../core/app";
import { h } from "../../core/dom";
import { confirmDialog, modal } from "../../core/ui";

/** What the server is told (`onConflict`); "fail" when no name is taken. */
export type ConflictAnswer = "fail" | "rename" | "replace";

export interface ConflictQuestion {
  kind: "copy" | "move";
  /** The names that are taken. */
  names: string[];
  /** How many items go in all. */
  total: number;
  /** The destination's name. */
  place: string;
  keepBoth: boolean;
  replace: boolean;
}

/** The names in a sentence: the first few, and how many more. */
export function nameList(names: string[], most = 4): string {
  const quoted = names.slice(0, most).map((name) => `“${name}”`);
  const more = names.length - quoted.length;
  if (more > 0) return `${quoted.join(", ")} and ${more} more`;
  const last = quoted.pop() ?? "";
  return quoted.length ? `${quoted.join(", ")} and ${last}` : last;
}

/** Ask; null when the person leaves it. */
export function askConflict(ctx: AppContext, question: ConflictQuestion): Promise<Exclude<ConflictAnswer, "fail"> | "skip" | null> {
  return new Promise((resolve) => {
    const { names, total, place, kind } = question;
    const others = total - names.length;
    const one = names.length === 1;
    const actions: NonNullable<Parameters<typeof modal>[0]["actions"]> = [
      { label: "Cancel", variant: "ghost", onClick: () => resolve(null) },
    ];
    if (others > 0) {
      actions.push({
        label: `Only ${kind} the other${others === 1 ? "" : ` ${others}`}`,
        variant: "ghost",
        onClick: () => resolve("skip"),
      });
    }
    if (question.replace) actions.push({ label: "Replace", variant: "danger", onClick: () => resolve("replace") });
    if (question.keepBoth) actions.push({ label: "Keep both", onClick: () => resolve("rename") });
    modal({
      within: ctx.root,
      title: one ? "This name is taken" : `${names.length} names are taken`,
      body: h(
        "div",
        { class: "col" },
        h("p", { class: "confirm-message" }, `“${place}” already has ${nameList(names)}.`),
        question.replace
          ? h(
              "p",
              { class: "small muted" },
              "Replace puts what is there now in the recycle bin; two folders of the same name become one. Keep both gives the new one a number.",
            )
          : question.keepBoth
            ? h("p", { class: "small muted" }, "Keep both gives the new one a number.")
            : null,
      ),
      actions,
      onClose: () => resolve(null),
    });
  });
}

/** After a restore that found the name taken: restore beside it? */
export function askRestoreBoth(ctx: AppContext, count: number): Promise<boolean> {
  return confirmDialog({
    within: ctx.root,
    title: "The name is taken again",
    message:
      count === 1
        ? "Something with the same name is there by now. Restore this one beside it, with a number after its name?"
        : "Some of the names are there by now, or chosen twice. Restore these beside them, with a number after the name?",
    confirmLabel: "Keep both",
  });
}
