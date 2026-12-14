// An app's addresses: RAST's own, the one under the base domain, and domains
// bought anywhere, each with what is left to do at its provider.

import { copyButton } from "../../core/components";
import { h } from "../../core/dom";
import { relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { confirmDialog, errorMessage } from "../../core/ui";
import { hint, panelSection } from "../controlpanel/panel";
import { domainFrom, domainSteps, fullDeployUrl, type DomainSetup, type ProjectView, type WebDomain } from "./model";
import { outLink, smallButton, textInput } from "./parts";
import type { Studio, TabPage } from "./studio";

const STATE: Record<WebDomain["state"], string> = { live: "Live", insecure: "Waiting for HTTPS", waiting: "Waiting for DNS" };

export function domainsTab(studio: Studio, id: string): TabPage {
  const { ctx } = studio;
  const body = h("div", { class: "st-scroll" }, h("p", { class: "st-none" }, "Reading the domains…"));
  const input = textInput("", "shop.example.com");
  input.setAttribute("aria-label", "A domain for this app");
  input.inputMode = "url";
  const addBtn = h("button", { class: "btn btn-primary", type: "submit" }, "Add domain");
  const form = h("form", { class: "st-add" }, input, addBtn);
  let setup: DomainSetup | null = null;
  let disposed = false;

  form.addEventListener("submit", (event) => {
    event.preventDefault();
    studio.act(addBtn, async () => {
      const domain = domainFrom(input.value);
      if (!domain) throw new Error("Write the domain, such as shop.example.com.");
      const p = await studio.change(id, "/domains", { domain });
      input.value = "";
      render();
      const added = p.domains.find((d) => d.domain === domain);
      if (added?.state === "live") ctx.toast.success(`${domain} opens ${p.name}.`);
    });
  });

  async function load(): Promise<void> {
    try {
      setup = await ctx.api.get<DomainSetup>("/api/studio/domains");
    } catch (error) {
      if (!setup && !disposed) body.replaceChildren(h("p", { class: "st-none" }, errorMessage(error)));
      return;
    }
    if (!disposed) render();
  }

  function render(): void {
    const p = studio.find(id);
    if (!p || !setup) return;
    const top = body.scrollTop;
    const typing = document.activeElement === input;
    const here = fullDeployUrl(window.location.origin, p.deployUrl);
    const toSetup = smallButton(setup.target ? "Domains of this server" : "Set up domains", () => void studio.go({ page: "domains", back: id }), { icon: "settings", primary: !setup.target });
    body.replaceChildren(
      panelSection("Addresses from RAST", [
        h("div", { class: "syn-field st-address" }, p.deployed ? outLink(here, here) : h("span", {}, here), copyButton(here, "Copy this address")),
        p.baseUrl ? h("div", { class: "syn-field st-address" }, p.deployed && p.visibility === "public" ? outLink(p.baseUrl, p.baseUrl) : h("span", {}, p.baseUrl), copyButton(p.baseUrl, "Copy this address")) : null,
      ]),
      panelSection(
        "Domains of your own",
        setup.target
          ? [
              hint("Use a domain bought anywhere: GoDaddy, Hostinger, Rumahweb, Cloudflare and others. Add it here, and RAST shows the DNS record it needs. Add example.com and www.example.com to answer at both."),
              form,
              ...(p.visibility === "public" || !p.domains.length ? [] : [h("p", { class: "st-aside" }, "This app is for some people only, so it opens at its RAST address. Its domains answer once Settings → Who can open it is Everyone with the address.")]),
              p.domains.length ? h("div", { class: "st-list is-flush" }, ...p.domains.map((d) => domainRow(p, d, setup!))) : null,
            ]
          : [hint("Before the first domain, tell RAST once how people reach this server. It takes a minute, and every app uses it."), h("div", { class: "st-buttons" }, toSetup)],
        { aside: setup.target ? toSetup : null },
      ),
    );
    body.scrollTop = top;
    if (typing) input.focus();
  }

  function domainRow(p: ProjectView, d: WebDomain, all: DomainSetup): HTMLElement {
    const at = `/domains/${encodeURIComponent(d.domain)}`;
    const remove = h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: `Remove ${d.domain}`, ariaLabel: `Remove ${d.domain}` }, iconSvg("trash", 15));
    remove.addEventListener("click", () =>
      studio.act(remove, async () => {
        const ok = await confirmDialog({
          within: ctx.root,
          title: `Remove ${d.domain}?`,
          message: `${d.domain} stops opening ${p.name}, which stays at /app/${p.slug}. The record at your DNS provider stays until you delete it there.`,
          confirmLabel: "Remove",
          danger: true,
        });
        if (!ok) return;
        const res = await ctx.api.request<{ project: ProjectView }>("DELETE", studio.path(p.id, at));
        studio.keep(res.project);
      }),
    );
    const live = d.state === "live";
    const steps = domainSteps(d, all);
    return h(
      "div",
      { class: "st-item" },
      h(
        "div",
        { class: "st-row" },
        h("span", { class: `st-dot is-${live ? "running" : "deploying"}` }),
        h(
          "span",
          { class: "st-row-text" },
          d.state === "waiting" ? h("strong", {}, d.domain) : h("strong", {}, outLink(`${live ? "https" : "http"}://${d.domain}/`, d.domain)),
          h("span", { class: "st-app-sub" }, [STATE[d.state], d.checkedAt ? `checked ${relativeTime(d.checkedAt)}` : ""].filter(Boolean).join(" · ")),
        ),
        h("div", { class: "st-row-actions" }, smallButton("Check now", (button) => studio.act(button, () => studio.change(p.id, `${at}/check`)), { icon: "refresh" }), remove),
      ),
      d.detail && !live ? h("p", { class: "st-row-more" }, d.detail) : null,
      steps.length ? todo(p, d, all, steps, at) : null,
    );
  }

  /** What is left to do at the providers, with the record to copy. */
  function todo(p: ProjectView, d: WebDomain, all: DomainSetup, steps: string[], at: string): HTMLElement {
    const cell = (label: string, value: string): HTMLElement => h("div", {}, h("dt", {}, label), h("dd", {}, h("code", {}, value), copyButton(value, `Copy ${label.toLowerCase()}`)));
    const byRast =
      all.cloudflare && d.record
        ? smallButton(
            "Add this record at Cloudflare",
            (button) =>
              studio.act(button, async () => {
                const res = await ctx.api.post<{ project: ProjectView; made: boolean }>(studio.path(p.id, `${at}/cloudflare`), {});
                studio.keep(res.project);
                ctx.toast.success(res.made ? `Added the record for ${d.domain} at Cloudflare.` : `Cloudflare has this record for ${d.domain} already.`);
              }),
            { primary: true },
          )
        : null;
    return h(
      "div",
      { class: "st-row-more st-todo" },
      h("ol", {}, ...steps.map((step) => h("li", {}, step))),
      d.record ? h("dl", { class: "st-record" }, cell("Type", d.record.kind), cell("Name", d.record.name), cell("Value", d.record.value)) : null,
      byRast,
      h("p", { class: "syn-hint" }, "RAST keeps checking and shows Live when it is done. A new record takes minutes; changed nameservers can take up to a day."),
    );
  }

  void load();
  return {
    el: body,
    update: () => void load(),
    dispose: () => (disposed = true),
  };
}
