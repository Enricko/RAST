// The Cloudflare API token RAST adds DNS records with: asked for once, where
// it is first needed or on the page for the whole server.

import { h } from "../../core/dom";
import { errorMessage, modal } from "../../core/ui";
import { CLOUDFLARE, type DomainSetup } from "./model";
import { outButton } from "./parts";
import type { Studio } from "./studio";

/** Ask for the token. `confirm` names the button; `then` runs once RAST keeps
 * the token, with the dialog closed. */
export function askForToken(studio: Studio, confirm: string, then: () => void): void {
  const { ctx } = studio;
  const token = h("input", { class: "input", type: "password", autocomplete: "off", spellcheck: false, placeholder: "Paste the token here", ariaLabel: "Cloudflare API token", dataset: { autofocus: "true", sync: "off" } });
  const problem = h("p", { class: "field-error", hidden: true, role: "alert" });
  const say = (text: string): never => {
    problem.textContent = text;
    problem.hidden = false;
    token.focus();
    throw new Error(text); // Keeps the dialog open.
  };
  token.addEventListener("input", () => (problem.hidden = true));
  token.addEventListener("keydown", (event) => {
    if (event.key !== "Enter") return;
    event.preventDefault();
    token.closest(".modal")?.querySelector<HTMLButtonElement>(".modal-foot .btn-primary")?.click();
  });
  modal({
    within: ctx.root,
    title: "Let RAST add records at Cloudflare",
    body: h(
      "div",
      { class: "st-token" },
      h("p", {}, "With an API token, RAST adds the DNS records of your apps' domains. It only adds: a record that leads elsewhere stays as it is."),
      h(
        "ol",
        {},
        h("li", {}, h("p", {}, "Make the token at Cloudflare. The page has its permissions filled in: go on to the summary and create it."), outButton(CLOUDFLARE.token, "Open Cloudflare", { title: "Opens the page for a new token in a new tab" })),
        h("li", {}, h("p", {}, "Cloudflare shows the token once. Copy it, and paste it here."), token, problem),
      ),
      h("p", { class: "syn-hint" }, "RAST keeps it encrypted and never shows it again."),
    ),
    actions: [
      { label: "Cancel", variant: "ghost", onClick: () => undefined },
      {
        label: confirm,
        variant: "primary",
        keepOpen: true,
        onClick: async (close) => {
          const text = token.value.trim();
          if (!text) say("Paste the token first.");
          await ctx.api.put<DomainSetup>("/api/studio/cloudflare", { token: text }).catch((error: unknown) => say(errorMessage(error)));
          close();
          then();
        },
      },
    ],
  });
}
