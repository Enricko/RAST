// An app's addresses: domains of its own, bought anywhere, its name under the
// base domain, and the one at RAST itself. Each says how it is, and one that
// waits what is in its way and what to do about that.

import { copyButton } from "../../core/components";
import { h } from "../../core/dom";
import { relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { confirmDialog, errorMessage } from "../../core/ui";
import { checkOption, hint, panelSection } from "../controlpanel/panel";
import { askForToken } from "./cloudflare";
import { domainFrom, fullDeployUrl, isBareDomain, waitsFor, type DomainNames, type DomainSetup, type ProjectView, type WebDomain } from "./model";
import { notice, outLink, redraw, rowList, smallButton, textInput, type ListRow } from "./parts";
import { wayInForm } from "./server-domains";
import type { Studio, TabPage } from "./studio";
import { wayView } from "./way";

/** The names offered at once. */
const MAX_OFFERS = 4;

/** What came of a domain's record; null: RAST has no token to make it with. */
type RecordAnswer = { made: boolean } | { error: string } | null;

export function domainsTab(studio: Studio, id: string): TabPage {
  const { ctx } = studio;
  const body = h("div", { class: "st-scroll" }, h("p", { class: "st-none" }, "Reading the domains…"));
  const top = h("div", { class: "st-hints" });
  const connectBox = h("div", {});
  const list = h("div", { class: "st-list" });
  const listBox = h("section", { class: "syn-section" }, h("h3", { class: "syn-section-title" }, "Addresses"), list);
  const drawTop = redraw(top);
  const drawConnect = redraw(connectBox);
  const drawRows = rowList(list);
  let setup: DomainSetup | null = null;
  let names: string[] = [];
  let disposed = false;
  /** Why RAST could not make a domain's record, until it is tried again. */
  const refused = new Map<string, string>();

  // ---------------------------------------------------------- a new one

  const input = textInput("", "shop.example.com");
  input.setAttribute("aria-label", "A domain for this app");
  input.setAttribute("autocapitalize", "none");
  input.inputMode = "url";
  const connect = h("button", { class: "btn btn-primary", type: "submit" }, "Connect");
  const form = h("form", { class: "st-add" }, input, connect);
  const www = checkOption({ label: "www", checked: true });
  www.el.hidden = true;
  const offers = h("div", { class: "st-offers", hidden: true });
  const way = hint();

  /** With `example.com`, people type `www.example.com` as well. */
  function alsoWww(): string {
    const domain = domainFrom(input.value);
    const other = `www.${domain}`;
    return isBareDomain(domain) && !studio.find(id)?.domains.some((d) => d.domain === other) ? other : "";
  }
  function typed(): void {
    const other = alsoWww();
    www.el.hidden = !other;
    www.el.querySelector("label > span")!.textContent = `Connect ${other} too`;
    renderOffers();
  }
  input.addEventListener("input", typed);

  form.addEventListener("submit", (event) => {
    event.preventDefault();
    studio.act(connect, async () => {
      const domain = domainFrom(input.value);
      if (!domain) {
        input.focus();
        throw new Error("Write the domain, such as shop.example.com.");
      }
      const other = www.input.checked ? alsoWww() : "";
      await add(domain);
      input.value = "";
      typed();
      if (other) await add(other);
      void readNames();
    });
  });

  async function add(domain: string): Promise<void> {
    const res = await ctx.api.post<{ project: ProjectView; record: RecordAnswer }>(studio.path(id, "/domains"), { domain, record: true });
    if (res.record && "error" in res.record) refused.set(domain, `RAST could not add the record: ${res.record.error}`);
    studio.keep(res.project);
    if (res.project.domains.find((d) => d.domain === domain)?.state === "live") ctx.toast.success(`${domain} opens ${res.project.name}.`);
  }

  /** Make a domain's record at Cloudflare. RAST asks for the token first when
   * it has none, and makes the records of the app's other domains with it. */
  function addRecord(domain: string, button: HTMLButtonElement | null): void {
    if (setup?.cloudflare) {
      studio.act(button, () => addRecords([domain]));
      return;
    }
    const others = (studio.find(id)?.domains ?? []).filter((d) => d.domain !== domain && d.dns.stop === "record" && !d.dns.cname && !d.dns.addresses.length).map((d) => d.domain);
    askForToken(studio, others.length ? "Save and add the records" : "Save and add the record", () => {
      if (setup) setup.cloudflare = true;
      studio.act(null, () => addRecords([domain, ...others]));
    });
  }

  async function addRecords(domains: string[]): Promise<void> {
    const made: string[] = [];
    for (const domain of domains) {
      try {
        const res = await ctx.api.post<{ project: ProjectView; made: boolean }>(studio.path(id, `/domains/${encodeURIComponent(domain)}/cloudflare`), {});
        refused.delete(domain);
        studio.keep(res.project);
        if (res.made) made.push(domain);
        else ctx.toast.success(`Cloudflare has the record for ${domain} already.`);
      } catch (error) {
        refused.set(domain, `RAST could not add the record: ${errorMessage(error)}`);
        renderList();
      }
    }
    if (made.length) ctx.toast.success(`Added the record${made.length === 1 ? "" : "s"} for ${made.join(" and ")}. RAST looks again in a moment.`);
  }

  // ---------------------------------------------------------- reading

  async function load(): Promise<void> {
    const first = setup === null;
    try {
      setup = await ctx.api.get<DomainSetup>("/api/studio/domains");
    } catch (error) {
      if (first && !disposed) body.replaceChildren(h("p", { class: "st-none" }, errorMessage(error)));
      return;
    }
    if (disposed) return;
    if (first) {
      body.replaceChildren(top, connectBox, listBox);
      void readNames();
    }
    render();
  }

  async function readNames(): Promise<void> {
    const found = await ctx.api.get<DomainNames>("/api/studio/domains/names", { project: id }).catch(() => null);
    if (!found || disposed) return;
    names = found.names;
    renderOffers();
  }

  // ---------------------------------------------------------- the page

  function renderOffers(): void {
    offers.hidden = !names.length || input.value.trim() !== "";
    if (offers.hidden) return;
    offers.replaceChildren(
      h("span", { class: "st-app-sub" }, "Free for this app:"),
      ...names.slice(0, MAX_OFFERS).map((name) =>
        smallButton(
          name,
          () => {
            input.value = name;
            typed();
            connect.focus();
          },
          { title: `Fill in ${name}` },
        ),
      ),
    );
  }

  /** Drawn again only when the way in changes: someone may be writing here. */
  function renderConnect(now: DomainSetup): void {
    const { target, chosen } = now;
    drawConnect([target, chosen], () => {
      if (!target) {
        return [
          panelSection("How do visitors reach this server?", [
            hint("Say it once, and every app can have domains. A Cloudflare Tunnel that runs on this server is found by itself."),
            wayInForm(studio, now, () => void load()).el,
          ]),
        ];
      }
      const through = target.kind === "address" ? `to ${target.value}` : target.kind === "hostname" ? `through ${target.value}` : chosen ? "through your Cloudflare Tunnel" : "through the Cloudflare Tunnel on this server";
      way.textContent = `Any domain works, wherever it was bought. Its visitors come ${through}.`;
      const all = smallButton("For every app", () => void studio.go({ page: "domains", back: id }), { icon: "settings", ghost: true, title: "How domains reach this server, and a name for every app" });
      return [panelSection("Connect a domain", [form, www.el, offers, way], { aside: all })];
    });
  }

  function render(): void {
    const p = studio.find(id);
    if (!p || !setup) return;
    const closed = p.visibility !== "public" && (p.domains.length > 0 || p.base !== null);
    drawTop([closed, p.visibility, p.name], () => [
      closed
        ? notice("info", p.visibility === "auth" ? "This app is for people signed in to RAST." : "This app is for its owner only.", "It opens at RAST's address. Its domains open it once it is for everyone.", [
            smallButton("Open it to everyone", (button) =>
              studio.act(button, async () => {
                studio.keep((await ctx.api.patch<{ project: ProjectView }>(studio.path(id), { visibility: "public" })).project);
                ctx.toast.success(`${p.name} is open to everyone with the address.`);
              }),
            ),
          ])
        : null,
    ]);
    renderConnect(setup);
    renderList();
  }

  function renderList(): void {
    const p = studio.find(id);
    if (!p || !setup) return;
    const now = setup;
    const opens = p.deployed && p.visibility === "public";
    const { base } = p;
    drawRows([
      ...ownRows(p, now),
      ...(base ? [{ id: "base", shows: [base, p.baseUrl, opens, now.baseDomain], make: () => baseRow(p, base, now) }] : []),
      { id: "rast", shows: [p.slug, p.deployUrl, p.deployed], make: () => rastRow(p) },
    ]);
  }

  function addressRow(options: { tone: string; url: string; text: string; opens: boolean; about: string; actions: Array<HTMLElement | null>; more?: HTMLElement | null }): HTMLElement {
    return h(
      "div",
      { class: "st-item" },
      h(
        "div",
        { class: "st-row" },
        h("span", { class: `st-dot is-${options.tone}` }),
        h("span", { class: "st-row-text" }, h("strong", {}, options.opens ? outLink(options.url, options.text) : options.text), h("span", { class: "st-app-sub" }, options.about)),
        h("div", { class: "st-row-actions" }, ...options.actions),
      ),
      options.more ? h("div", { class: "st-row-more" }, options.more) : null,
    );
  }

  function ownRows(p: ProjectView, now: DomainSetup): ListRow[] {
    /** Domains of one zone wait for the same nameservers: said once. */
    const told = new Map<string, string>();
    return p.domains.map((d) => {
      const { zone, stop } = d.dns;
      const same = d.state !== "live" && stop === "nameservers" && zone ? told.get(zone) : undefined;
      if (d.state !== "live" && stop === "nameservers" && zone && !same) told.set(zone, d.domain);
      const about =
        d.state === "live"
          ? p.deployed
            ? "Live, with HTTPS"
            : "Leads here, and opens the app once it is deployed"
          : [waitsFor(d), d.checkedAt ? `checked ${relativeTime(d.checkedAt)}` : ""].filter(Boolean).join(" · ");
      const problem = stop === "record" ? refused.get(d.domain) : undefined;
      return {
        id: `own ${d.domain}`,
        shows: [d, about, same, problem, p.deployed, p.visibility, p.name, p.slug, d.state === "live" ? null : now],
        make: () => ownRow(p, d, now, about, same, problem),
      };
    });
  }

  function ownRow(p: ProjectView, d: WebDomain, now: DomainSetup, about: string, same?: string, problem?: string): HTMLElement {
    const at = `/domains/${encodeURIComponent(d.domain)}`;
    const url = `https://${d.domain}/`;
    const remove = h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: `Remove ${d.domain}`, ariaLabel: `Remove ${d.domain}` }, iconSvg("trash", 15));
    remove.addEventListener("click", () =>
      studio.act(remove, async () => {
        const ok = await confirmDialog({
          within: ctx.root,
          title: `Remove ${d.domain}?`,
          message: `${d.domain} stops opening ${p.name}, which stays at /app/${p.slug}. Its DNS record stays until you delete it there.`,
          confirmLabel: "Remove",
          danger: true,
        });
        if (!ok) return;
        const res = await ctx.api.request<{ project: ProjectView }>("DELETE", studio.path(id, at));
        refused.delete(d.domain);
        studio.keep(res.project);
        void readNames();
      }),
    );
    if (d.state === "live") return addressRow({ tone: "running", url, text: d.domain, opens: p.deployed && p.visibility === "public", about, actions: [copyButton(url, `Copy ${url}`), remove] });
    return addressRow({
      tone: "staged",
      url,
      text: d.domain,
      opens: false,
      about,
      actions: [smallButton("Check now", (button) => studio.act(button, () => studio.change(id, `${at}/check`)), { icon: "refresh", ghost: true, compact: true }), remove],
      more: same ? hint(`It needs the same as ${same}.`) : wayView(d, now, { addRecord: (button) => addRecord(d.domain, button), problem }),
    });
  }

  function baseRow(p: ProjectView, base: NonNullable<ProjectView["base"]>, now: DomainSetup): HTMLElement {
    const under = now.baseDomain ?? "";
    const url = `https://${base.domain}/`;
    if (p.baseUrl) return addressRow({ tone: "running", url, text: base.domain, opens: p.deployed && p.visibility === "public", about: `Its name under ${under}, like every app's`, actions: [copyButton(url, `Copy ${url}`)] });
    if (base.taken) return addressRow({ tone: "stopped", url, text: base.domain, opens: false, about: `Not this app's: the tunnel sends this name to ${base.taken}`, actions: [] });
    return addressRow({ tone: "staged", url, text: base.domain, opens: false, about: `Waits until the names under ${under} lead here`, actions: [smallButton("See what is left", () => void studio.go({ page: "domains", back: id }), { ghost: true })] });
  }

  function rastRow(p: ProjectView): HTMLElement {
    const url = fullDeployUrl(window.location.origin, p.deployUrl);
    return addressRow({ tone: p.deployed ? "running" : "new", url, text: `${window.location.host}/app/${p.slug}`, opens: p.deployed, about: p.deployed ? "Always there, at RAST's own address" : "Opens once the app is deployed", actions: [copyButton(url, `Copy ${url}`)] });
  }

  void load();
  return {
    el: body,
    update: () => void load(),
    dispose: () => (disposed = true),
  };
}
