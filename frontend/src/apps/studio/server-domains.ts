// How domains reach this server: said once, for every app. The way in, a
// base domain that gives each app a name of its own, and the Cloudflare
// token RAST adds DNS records with.

import { copyButton } from "../../core/components";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { errorMessage } from "../../core/ui";
import { hint, panelSection, radioGroup } from "../controlpanel/panel";
import { domainFrom, type DomainSetup } from "./model";
import { formRow, smallButton, textInput } from "./parts";
import type { Page, Studio } from "./studio";

type Kind = NonNullable<DomainSetup["target"]>["kind"];

const WAYS: Array<{ value: Kind; label: string; hint: string }> = [
  { value: "tunnel", label: "A Cloudflare Tunnel", hint: "The server has no open ports; Cloudflare brings visitors in. Domains have their DNS at Cloudflare." },
  { value: "address", label: "Its public IP address", hint: "Ports 80 and 443 of the address reach this server, and Caddy or nginx answers there." },
  { value: "hostname", label: "A host name that leads here", hint: "A name whose DNS leads to this server already. Domains point to it with a CNAME." },
];

const VALUE: Record<Kind, { label: string; example: string; where: string }> = {
  tunnel: { label: "Tunnel ID", example: "1b2c3d4e-…", where: "In Cloudflare: Zero Trust → Networks → Tunnels." },
  address: { label: "IP address", example: "203.0.113.9", where: "The address your provider gave this server." },
  hostname: { label: "Host name", example: "apps.example.com", where: "Such as a name of your dynamic DNS." },
};

export function serverDomainsPage(studio: Studio, back?: string): Page {
  const { ctx } = studio;
  const from = back ? studio.find(back) : undefined;
  const backBtn = h("button", { class: "btn btn-ghost btn-icon btn-sm st-back", type: "button", title: from ? `Back to ${from.name}` : "All web apps", ariaLabel: from ? `Back to ${from.name}` : "All web apps" }, iconSvg("arrowLeft", 17));
  backBtn.addEventListener("click", () => void studio.go(from ? { page: "app", id: from.id, tab: "domains" } : { page: "home" }));
  const head = h("header", { class: "st-head is-app" }, backBtn, h("div", { class: "st-head-main" }, h("h2", { class: "st-title" }, "Domains of this server"), h("p", { class: "st-head-text" }, "Said once, and used by every web app.")));
  const body = h("div", { class: "st-scroll" }, h("p", { class: "st-none" }, "Reading how this server is reached…"));
  const el = h("div", { class: "st-page" }, head, body);
  let dirty = false;
  let disposed = false;
  body.addEventListener("input", () => (dirty = true));

  async function load(): Promise<void> {
    try {
      const setup = await ctx.api.get<DomainSetup>("/api/studio/domains");
      if (disposed || dirty) return;
      body.replaceChildren(wayIn(setup), baseDomain(setup), cloudflare(setup));
    } catch (error) {
      if (!disposed && !dirty) body.replaceChildren(h("p", { class: "st-none" }, errorMessage(error)));
    }
  }

  /** Send a form, then show what the server has now. */
  function save(button: HTMLButtonElement, work: () => Promise<string>): void {
    studio.act(button, async () => {
      const said = await work();
      dirty = false;
      ctx.toast.success(said);
      await Promise.all([load(), studio.reload()]);
    });
  }

  function wayIn(setup: DomainSetup): HTMLElement {
    let kind: Kind = setup.target?.kind ?? "tunnel";
    const value = textInput(setup.target?.value ?? "");
    const row = h("div", {});
    const once = h("div", { class: "st-aside" });
    const listen = setup.listen ?? "127.0.0.1:8722";
    const to = `http://${listen}`;
    const show = (): void => {
      const text = VALUE[kind];
      value.placeholder = text.example;
      row.replaceChildren(formRow(text.label, value, text.where));
      const target = h("span", { class: "st-inline-code" }, h("code", {}, to), copyButton(to, "Copy this address"));
      once.replaceChildren(
        h("strong", {}, "Do this once"),
        kind === "tunnel"
          ? h("span", {}, "In the tunnel's settings, let the last rule, which takes every other name, go to ", target, ". Names that have a rule of their own stay as they are.")
          : h("span", {}, kind === "address" ? "Let your web server (Caddy, nginx) get the certificates and hand every other name to " : "Let the proxy behind that name hand every other name to ", target, ", keeping the Host header."),
      );
    };
    const ways = radioGroup({
      name: `st-way-${Math.random().toString(36).slice(2, 8)}`,
      value: kind,
      choices: WAYS,
      onChange: (next) => {
        kind = next as Kind;
        value.value = kind === setup.target?.kind ? setup.target.value : "";
        show();
      },
    });
    ways.el.setAttribute("aria-label", "How people reach this server");
    show();
    return panelSection("How people reach this server", [
      ways.el,
      row,
      once,
      setup.listening ? null : h("p", { class: "st-error" }, setup.listen ? `RAST could not open ${setup.listen}: another program uses it. Choose another apps_bind in rast.toml and restart RAST.` : "Domains are turned off in rast.toml (apps_bind)."),
      h(
        "div",
        { class: "st-buttons" },
        smallButton(
          "Save",
          (button) =>
            save(button, async () => {
              await ctx.api.put("/api/studio/domains", { kind, value: value.value.trim() });
              return "Saved. Add a domain in an app's Domains.";
            }),
          { primary: !setup.target },
        ),
      ),
    ]);
  }

  function baseDomain(setup: DomainSetup): HTMLElement {
    const base = textInput(setup.baseDomain ?? "", "apps.example.com");
    const example = setup.baseDomain ?? "apps.example.com";
    const listen = setup.listen ?? "127.0.0.1:8722";
    return panelSection("A name for every app", [
      hint(`Optional. With a base domain, each app answers at its own name under it, such as shop.${example}, and a deployment that waits for Promote at shop--staging.${example}.`),
      formRow("Base domain", base, `It takes one DNS record, *.${example}, that leads to this server, and certificates for those names. Caddy's on-demand TLS asks http://${listen}/.well-known/rast-web-app-domain first. Leave it empty for none.`),
      h(
        "div",
        { class: "st-buttons" },
        smallButton("Save", (button) =>
          save(button, async () => {
            const domain = base.value.trim() ? domainFrom(base.value) : "";
            if (base.value.trim() && !domain) throw new Error("Write the domain, such as apps.example.com.");
            await ctx.api.put("/api/studio/base-domain", { domain });
            return domain ? `Apps answer at their name under ${domain}.` : "Saved.";
          }),
        ),
        setup.baseDomain && setup.cloudflare
          ? smallButton(`Add *.${setup.baseDomain} at Cloudflare`, (button) =>
              save(button, async () => {
                const res = await ctx.api.post<DomainSetup & { made: boolean }>("/api/studio/base-domain/cloudflare", {});
                return res.made ? `Added *.${setup.baseDomain} at Cloudflare.` : `Cloudflare has *.${setup.baseDomain} already.`;
              }),
            )
          : null,
      ),
    ]);
  }

  function cloudflare(setup: DomainSetup): HTMLElement {
    const token = h("input", { class: "input", type: "password", autocomplete: "off", spellcheck: false, placeholder: setup.cloudflare ? "Kept. Write a new one to replace it." : "Paste the token" });
    return panelSection("Cloudflare adds the records by itself", [
      hint("Optional, for domains whose DNS is at Cloudflare: with a token, RAST adds the DNS records for you. It only adds records; one that leads elsewhere stays as it is."),
      formRow("API token", token, "Make it in Cloudflare: My Profile → API Tokens → Create Token, with Zone → Zone → Read and Zone → DNS → Edit, for the zones of your apps. RAST keeps it encrypted and never shows it again."),
      h(
        "div",
        { class: "st-buttons" },
        smallButton("Save token", (button) =>
          save(button, async () => {
            const value = token.value.trim();
            if (!value) throw new Error("Paste the token first.");
            await ctx.api.put("/api/studio/cloudflare", { token: value });
            return "Cloudflare accepted the token.";
          }),
        ),
        setup.cloudflare
          ? smallButton(
              "Forget token",
              (button) =>
                save(button, async () => {
                  await ctx.api.put("/api/studio/cloudflare", { token: "" });
                  return "Forgot the token.";
                }),
              { ghost: true },
            )
          : null,
      ),
    ]);
  }

  void load();
  return { el, dirty: () => dirty, dispose: () => (disposed = true) };
}
