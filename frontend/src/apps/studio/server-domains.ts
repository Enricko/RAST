// How domains reach this server, for every app: the way in, which RAST finds
// by itself when it is a Cloudflare Tunnel here; one domain that gives each
// app a name of its own; and the token RAST adds DNS records with.

import { copyButton } from "../../core/components";
import { h } from "../../core/dom";
import { relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { confirmDialog, errorMessage } from "../../core/ui";
import { hint, panelSection, radioGroup, valueRow } from "../controlpanel/panel";
import { askForToken } from "./cloudflare";
import { appsAddress, domainFrom, tunnelTodo, waitsFor, type DomainNames, type DomainSetup, type WebDomain } from "./model";
import { formRow, smallButton, textInput } from "./parts";
import type { Page, Studio } from "./studio";
import { todoView, wayView } from "./way";

type Kind = NonNullable<DomainSetup["target"]>["kind"];

const WAYS: Array<{ value: Kind; label: string; hint: string }> = [
  { value: "address", label: "Its public IP address", hint: "Ports 80 and 443 lead here, and Caddy or nginx answers." },
  { value: "hostname", label: "A host name that leads here", hint: "Such as a name of your dynamic DNS." },
  { value: "tunnel", label: "A Cloudflare Tunnel RAST did not find", hint: "Such as one whose client runs on another machine." },
];

const VALUE: Record<Kind, { label: string; missing: string; example: string; where: string }> = {
  tunnel: { label: "Tunnel ID", missing: "Write the tunnel's ID first.", example: "1b2c3d4e-0000-4000-8000-123456789abc", where: "In Cloudflare: Networking → Tunnels." },
  address: { label: "IP address", missing: "Write the IP address first.", example: "203.0.113.9", where: "The address your provider gave this server." },
  hostname: { label: "Host name", missing: "Write the host name first.", example: "home.example.com", where: "Domains point to it with a CNAME record." },
};

const WAY_NAME: Record<Kind, string> = { tunnel: "Cloudflare Tunnel", address: "Public IP address", hostname: "Host name" };

export interface WayInForm {
  el: HTMLElement;
  /** Something is written in it. */
  typed(): boolean;
}

/** Choose the way in by hand; `done` once it is saved. */
export function wayInForm(studio: Studio, setup: DomainSetup, done: () => void, cancel?: () => void): WayInForm {
  const before = setup.chosen ? setup.target : null;
  let kind: Kind = before?.kind ?? "address";
  const value = textInput(before?.value ?? "");
  const row = h("div", {});
  const show = (): void => {
    value.placeholder = VALUE[kind].example;
    row.replaceChildren(formRow(VALUE[kind].label, value, VALUE[kind].where));
  };
  const ways = radioGroup({
    name: `st-way-${Math.random().toString(36).slice(2, 8)}`,
    value: kind,
    choices: WAYS,
    onChange: (next) => {
      kind = next as Kind;
      value.value = kind === before?.kind ? before.value : "";
      show();
    },
  });
  ways.el.setAttribute("aria-label", "How visitors reach this server");
  show();
  const save = h("button", { class: "btn btn-sm btn-primary", type: "submit" }, "Save");
  const el = h("form", {}, ways.el, row, h("div", { class: "st-buttons" }, save, cancel ? smallButton("Cancel", () => cancel(), { ghost: true }) : null));
  el.addEventListener("submit", (event) => {
    event.preventDefault();
    studio.act(save, async () => {
      const text = value.value.trim();
      if (!text) {
        value.focus();
        throw new Error(VALUE[kind].missing);
      }
      await studio.ctx.api.put("/api/studio/domains", { kind, value: text });
      studio.ctx.toast.success("Saved. Apps can have domains now.");
      done();
      await studio.reload();
    });
  });
  return { el, typed: () => value.value.trim() !== "" && value.value.trim() !== before?.value };
}

export function serverDomainsPage(studio: Studio, back?: string): Page {
  const { ctx } = studio;
  const from = back ? studio.find(back) : undefined;
  const backBtn = h("button", { class: "btn btn-ghost btn-icon btn-sm st-back", type: "button", title: from ? `Back to ${from.name}` : "All web apps", ariaLabel: from ? `Back to ${from.name}` : "All web apps" }, iconSvg("arrowLeft", 17));
  backBtn.addEventListener("click", () => void studio.go(from ? { page: "app", id: from.id, tab: "domains" } : { page: "home" }));
  const head = h("header", { class: "st-head is-app" }, backBtn, h("div", { class: "st-head-main" }, h("h2", { class: "st-title" }, "Domains for every app"), h("p", { class: "st-head-text" }, "How visitors reach this server, and a name for each app.")));
  const wayBox = h("div", {});
  const baseBox = h("div", {});
  const tokenBox = h("div", {});
  const body = h("div", { class: "st-scroll" }, h("p", { class: "st-none" }, "Reading how this server is reached…"));
  const el = h("div", { class: "st-page" }, head, body);
  let setup: DomainSetup | null = null;
  let zones: string[] = [];
  let disposed = false;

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
      body.replaceChildren(wayBox, baseBox, tokenBox);
      void readZones();
    }
    render(setup);
  }

  async function readZones(): Promise<void> {
    const found = await ctx.api.get<DomainNames>("/api/studio/domains/names").catch(() => null);
    if (!found || disposed || !setup) return;
    zones = found.zones;
    renderBase(setup);
  }

  /** Do something, say what came of it, and show what the server has now. */
  function save(button: HTMLButtonElement | null, work: () => Promise<string>): void {
    studio.act(button, async () => {
      const said = await work();
      if (said) ctx.toast.success(said);
      await Promise.all([load(), studio.reload()]);
    });
  }

  function render(now: DomainSetup): void {
    renderWay(now);
    renderBase(now);
    renderToken(now);
  }

  // ---------------------------------------------------------- the way in

  /** The form, while it is open: what is around it may change meanwhile. */
  let form: WayInForm | null = null;
  /** It was asked for, with a way in already there. */
  let editing = false;

  function openForm(now: DomainSetup): void {
    const close = (): void => {
      form = null;
      editing = false;
    };
    form = wayInForm(
      studio,
      now,
      () => {
        close();
        void load();
      },
      now.target
        ? () => {
            close();
            renderWay(setup!);
          }
        : undefined,
    );
    wayBox.replaceChildren(panelSection("How visitors reach this server", [now.target ? null : hint("A Cloudflare Tunnel that runs on this server is found by itself."), form.el]));
  }

  function renderWay(now: DomainSetup): void {
    if (form && (editing || !now.target || form.typed())) return;
    const { target, tunnel, chosen } = now;
    if (!target) {
      openForm(now);
      return;
    }
    form = null;
    const here = target.kind === "tunnel" && tunnel?.id === target.value ? tunnel : null;
    const other = smallButton(
      chosen ? "Change" : "Use another way",
      () => {
        openForm(setup!);
        editing = true;
      },
      { ghost: true },
    );
    const copyable = (text: string, what: string): [Node, Node] => [h("code", {}, text), copyButton(text, `Copy ${what}`)];
    const rows: Array<HTMLElement | null> = [valueRow("Way in", chosen ? WAY_NAME[target.kind] : "Cloudflare Tunnel, found on this server", other)];
    if (here) {
      rows.push(
        valueRow("Connection", state(here.connected, here.connected ? "Connected to Cloudflare" : "Not connected")),
        valueRow("Hands over to RAST", state(here.passes, here.passes ? "Every name without a rule of its own" : here.others ? `Not yet: other names go to ${here.others}` : "Not yet")),
      );
    } else if (!chosen) rows.push(valueRow("Connection", state(false, "Not running now")));
    rows.push(valueRow(VALUE[target.kind].label, ...copyable(target.value, "it")));
    const todo = tunnelTodo(now);
    if (todo) rows.push(h("div", { class: "st-way-now" }, ...todoView(todo)));
    if (chosen && !here) {
      const to = appsAddress(now);
      rows.push(
        valueRow("RAST answers at", ...copyable(to, "this address")),
        hint(target.kind === "tunnel" ? "Let the tunnel hand every name without a rule of its own to this address." : "Let your web server (Caddy, nginx) hand every name it does not know to this address, with the Host header as it came."),
      );
    }
    if (!now.listening) rows.push(h("p", { class: "st-error" }, now.listen ? `RAST could not open ${now.listen}: another program uses it. Choose another apps_bind in rast.toml and restart RAST.` : "Domains are turned off in rast.toml (apps_bind)."));
    if (chosen && tunnel && !here) {
      rows.push(
        h(
          "div",
          { class: "st-buttons" },
          smallButton("Use the tunnel on this server", (button) =>
            save(button, async () => {
              await ctx.api.put("/api/studio/domains", { kind: "found" });
              return "Domains lead to the tunnel on this server.";
            }),
          ),
        ),
      );
    }
    wayBox.replaceChildren(panelSection("How visitors reach this server", rows));
  }

  const state = (good: boolean, text: string): HTMLElement => h("span", { class: "st-status" }, h("span", { class: `st-dot is-${good ? "running" : "failed"}` }), h("span", {}, text));

  // ---------------------------------------------------------- a name for each

  const base = textInput("", "example.com");
  base.setAttribute("aria-label", "The domain the apps get their names under");
  base.setAttribute("autocapitalize", "none");
  base.inputMode = "url";
  const use = h("button", { class: "btn btn-primary", type: "submit" }, "Use it");
  const offers = h("div", { class: "st-offers", hidden: true });
  const baseForm = h("form", { class: "st-add" }, base, use);
  let changing = false;
  let recordProblem = "";
  base.addEventListener("input", () => renderOffers());
  baseForm.addEventListener("submit", (event) => {
    event.preventDefault();
    save(use, async () => {
      const domain = domainFrom(base.value);
      if (!domain) {
        base.focus();
        throw new Error("Write the domain, such as example.com.");
      }
      await ctx.api.put("/api/studio/base-domain", { domain });
      base.value = "";
      changing = false;
      recordProblem = "";
      return "";
    });
  });

  function addRecord(button: HTMLButtonElement | null): void {
    if (!setup?.cloudflare) {
      askForToken(studio, "Save and add the record", () => {
        if (setup) setup.cloudflare = true;
        addRecord(null);
      });
      return;
    }
    save(button, async () => {
      try {
        const res = await ctx.api.post<{ made: boolean }>("/api/studio/base-domain/cloudflare", {});
        recordProblem = "";
        return res.made ? "Added the record. RAST looks again in a moment." : "Cloudflare has this record already.";
      } catch (error) {
        recordProblem = `RAST could not add the record: ${errorMessage(error)}`;
        return "";
      }
    });
  }

  /** An app's name, to show what the names look like. */
  const example = (): string => studio.projects()[0]?.slug ?? "shop";

  function renderOffers(): void {
    offers.hidden = !zones.length || base.value.trim() !== "";
    if (offers.hidden) return;
    offers.replaceChildren(
      h("span", { class: "st-app-sub" }, "Ready to use:"),
      ...zones.slice(0, 4).map((zone) =>
        smallButton(
          zone,
          () => {
            base.value = zone;
            renderOffers();
            use.focus();
          },
          { title: `Fill in ${zone}` },
        ),
      ),
    );
  }

  function renderBase(now: DomainSetup): void {
    const d = now.base;
    if (d && !changing) {
      baseBox.replaceChildren(h("section", { class: "syn-section" }, h("h3", { class: "syn-section-title" }, "A name for every app"), h("div", { class: "st-list" }, baseItem(d, now))));
      return;
    }
    renderOffers();
    // The same form, so what is being written stays.
    if (baseForm.isConnected) return;
    const stop = (): void => {
      changing = false;
      base.value = "";
      renderBase(setup!);
    };
    baseBox.replaceChildren(
      panelSection("A name for every app", [
        baseForm,
        offers,
        hint(`Each app then opens at a name of its own under this domain, such as ${example()}.${zones[0] ?? "example.com"}, with one DNS record for all of them. Names that have a record already stay as they are.`),
        d ? h("div", { class: "st-buttons" }, smallButton("Cancel", stop, { ghost: true })) : null,
      ]),
    );
  }

  function baseItem(d: WebDomain, now: DomainSetup): HTMLElement {
    const live = d.state === "live";
    const change = smallButton(
      "Change",
      () => {
        changing = true;
        base.value = d.domain;
        renderBase(setup!);
        base.select();
      },
      { ghost: true },
    );
    const off = smallButton(
      "Turn off",
      (button) =>
        studio.act(button, async () => {
          const ok = await confirmDialog({
            within: ctx.root,
            title: "Turn off the name for every app?",
            message: `Apps stop opening under ${d.domain}. Their own domains and their address at RAST stay.`,
            confirmLabel: "Turn off",
          });
          if (!ok) return;
          await ctx.api.put("/api/studio/base-domain", { domain: "" });
          await Promise.all([load(), studio.reload()]);
        }),
      { ghost: true },
    );
    const check = smallButton(
      "Check now",
      (button) =>
        studio.act(button, async () => {
          setup = await ctx.api.post<DomainSetup>("/api/studio/base-domain/check", {});
          render(setup);
        }),
      { icon: "refresh", ghost: true, compact: true },
    );
    return h(
      "div",
      { class: "st-item" },
      h(
        "div",
        { class: "st-row" },
        h("span", { class: `st-dot is-${live ? "running" : "staged"}` }),
        h(
          "span",
          { class: "st-row-text" },
          h("strong", {}, `*.${d.domain}`),
          h("span", { class: "st-app-sub" }, live ? `Live. Apps open at names such as ${example()}.${d.domain}` : [waitsFor(d), d.checkedAt ? `checked ${relativeTime(d.checkedAt)}` : ""].filter(Boolean).join(" · ")),
        ),
        h("div", { class: "st-row-actions" }, live ? null : check, change, off),
      ),
      live ? null : h("div", { class: "st-row-more" }, wayView(d, now, { base: true, addRecord, problem: d.dns.stop === "record" ? recordProblem : undefined })),
    );
  }

  // ---------------------------------------------------------- records

  function renderToken(now: DomainSetup): void {
    const kept = now.cloudflare;
    const button = kept
      ? smallButton("Forget the token", (pressed) =>
          save(pressed, async () => {
            await ctx.api.put("/api/studio/cloudflare", { token: "" });
            return "RAST forgot the token. You can delete it at Cloudflare too.";
          }),
        )
      : smallButton("Add a token", () => askForToken(studio, "Save the token", () => save(null, () => Promise.resolve("RAST adds the records from now on."))));
    const text = kept ? "Connecting a domain makes its DNS record too. A record that leads elsewhere stays as it is." : "With an API token, connecting a domain makes its DNS record too.";
    tokenBox.replaceChildren(panelSection("Records at Cloudflare", [h("div", { class: "syn-field st-act" }, h("div", {}, h("strong", {}, kept ? "RAST adds them by itself" : "Let RAST add them"), h("p", { class: "syn-hint" }, text)), button)]));
  }

  void load();
  return {
    el,
    update: () => void load(),
    dirty: () => Boolean(form?.typed()) || (base.isConnected && base.value.trim() !== "" && base.value.trim() !== (setup?.baseDomain ?? "")),
    dispose: () => (disposed = true),
  };
}
