// The commands of the account's workspaces that wait for its word
// (`rast docker restart web`, typed in VS Code or by an AI program there):
// cards above the taskbar, each with the command itself and three answers.
//
// The cards take no keyboard: what somebody types into another window can
// never allow a command. A card that has just come up, or moved, takes no
// click for a moment either.

import type { ApiClient } from "../core/api";
import { h } from "../core/dom";
import { errorMessage } from "../core/ui";

/** One waiting command, as `GET /api/cli/asks` has it. */
export interface CliAsk {
  id: string;
  /** The command as it was typed. */
  line: string;
  /** What was piped in, or how it begins. */
  input: string | null;
  cwd: string;
  /** The program whose workspace it comes from ("VS Code"). */
  from: string;
  /** What can be allowed for a while ("docker restart"); null: asked about every time. */
  kind: string | null;
  /** What it means, where the command does not say it. */
  about: string | null;
}

export type CliAnswer = "once" | "awhile" | "no";

/** How long a card that came up or moved takes no click. */
export const REST_MS = 600;

/** Asks as the server sends them; anything else is left out. */
export function readAsks(value: unknown): CliAsk[] {
  const list = (value as { asks?: unknown } | null)?.asks;
  if (!Array.isArray(list)) return [];
  const text = (one: unknown): string | null => (typeof one === "string" ? one : null);
  return list.flatMap((one: Record<string, unknown> | null) => {
    const [id, line] = [text(one?.id), text(one?.line)];
    if (!one || !id || !line) return [];
    return [{ id, line, input: text(one.input), cwd: text(one.cwd) ?? "", from: text(one.from) ?? "RAST", kind: text(one.kind), about: text(one.about) }];
  });
}

/** The answers a card offers, the careful one first. */
export function answersFor(ask: CliAsk): Array<{ answer: CliAnswer; label: string }> {
  return [
    { answer: "no", label: "No" },
    ...(ask.kind ? [{ answer: "awhile" as const, label: `Allow ${ask.kind} for 1 hour` }] : []),
    { answer: "once", label: "Allow" },
  ];
}

export interface CliAsks {
  /** Look again: the list changed, or events were missed. */
  refresh(): void;
  dispose(): void;
}

export function mountCliAsks(parent: HTMLElement, api: Pick<ApiClient, "get" | "post">, failed: (message: string) => void): CliAsks {
  const box = h("div", { class: "cli-asks", role: "region", ariaLabel: "Commands waiting for you" });
  box.setAttribute("aria-live", "polite");
  parent.append(box);
  const cards = new Map<string, HTMLElement>();
  let ready = 0;
  let turn = 0;
  let disposed = false;

  const answer = async (ask: CliAsk, said: CliAnswer, card: HTMLElement): Promise<void> => {
    if (performance.now() < ready) return;
    for (const button of card.querySelectorAll("button")) button.disabled = true;
    try {
      await api.post(`/api/cli/asks/${encodeURIComponent(ask.id)}`, { answer: said });
    } catch (error) {
      failed(errorMessage(error));
    }
    refresh();
  };

  const cardOf = (ask: CliAsk): HTMLElement => {
    const card = h("div", { class: "cli-ask", role: "group", ariaLabel: `${ask.from} asks` });
    card.append(
      h("div", { class: "cli-ask-from" }, h("strong", {}, ask.from), ask.cwd ? " wants to run" : " wants to"),
      h("code", { class: "cli-ask-line" }, ask.line),
    );
    if (ask.input) card.append(h("pre", { class: "cli-ask-input" }, ask.input));
    if (ask.about) card.append(h("div", { class: "cli-ask-about" }, ask.about));
    const row = h("div", { class: "cli-ask-row" });
    for (const { answer: said, label } of answersFor(ask)) {
      const button = h("button", { class: `btn btn-sm ${said === "once" ? "btn-primary" : "btn-ghost"}`, type: "button" }, label);
      // Neither the click nor the card takes the keyboard from the window in front.
      button.addEventListener("mousedown", (event) => event.preventDefault());
      // Only a real click: an AI program that uses the desktop (shell/hand) answers nothing.
      button.addEventListener("click", (event) => {
        if (event.isTrusted) void answer(ask, said, card);
      });
      row.append(button);
    }
    card.append(row);
    return card;
  };

  const show = (asks: CliAsk[]): void => {
    const now = asks.map((ask) => ask.id).join();
    if (now === [...cards.keys()].join()) {
      // The same cards: an answer that failed can be given again.
      for (const button of box.querySelectorAll("button")) button.disabled = false;
      return;
    }
    const kept = new Map(cards);
    cards.clear();
    for (const ask of asks) cards.set(ask.id, kept.get(ask.id) ?? cardOf(ask));
    box.replaceChildren(...cards.values());
    ready = performance.now() + REST_MS;
  };

  const refresh = (): void => {
    const mine = ++turn;
    api.get<unknown>("/api/cli/asks").then(
      (value) => {
        if (!disposed && mine === turn) show(readAsks(value));
      },
      // An older RAST, or a visitor: there is nothing to answer.
      () => {
        if (!disposed && mine === turn) show([]);
      },
    );
  };

  refresh();
  return {
    refresh,
    dispose() {
      disposed = true;
      box.remove();
    },
  };
}
