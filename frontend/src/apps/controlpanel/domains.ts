// Control Panel → Security → Domains: names such as notes.example.com that
// open a program of this server (GET /api/security/domains). A name is
// checked the way its visitors come; the row says where that stops and what
// to do. DNS records are made at Cloudflare once RAST has a token. Live
// through `security.changed` (part "domains").

import { sharedDialog } from "../../core/shared-dialog";
import { apiErrorMessage } from "../../core/api";
import { banner, codeValue } from "../../core/components";
import { h } from "../../core/dom";
import { relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { debounceTask, getRealtime } from "../../core/realtime";
import { confirmDialog, modal } from "../../core/ui";
import { domainStatus, domainSteps, typedDomain, WHO, whoWords, zoneOf, type DomainsView, type ServerDomain, type Who } from "./domains-logic";
import { emptyList, expandRow, hint, liveLabel, panelSection, radioGroup, toolbar, toolButton, valueRow } from "./panel";
import { portNumber } from "./ports-logic";
import type { PanelContext } from "./security";

const POLL_MS = 20_000;
const TOKEN_PAGE = "https://dash.cloudflare.com/profile/api-tokens";

export async function renderDomainsPanel(p: PanelContext): Promise<() => void> {
  const { ctx, host, actions } = p;
  let view = await ctx.api.get<DomainsView>("/api/security/domains");
  let stopped = false;
  let shown = "";
  /** Rows whose details are open; a new domain opens by itself. */
  const open = new Set<string>();
  actions.replaceChildren(liveLabel());
  const top = h("div", { class: "sec-ports-top" });
  const body = h("div", { class: "syn-body" });
  host.append(top, body);

  const hasWay = (): boolean => Boolean(view.ways.tunnel || view.ways.address || view.ways.hostname);
  const url = (one: ServerDomain): string => `${one.state === "live" ? "https" : "http"}://${one.domain}/`;

  async function act<T>(work: () => Promise<T>): Promise<T | null> {
    try {
      return await work();
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
      return null;
    }
  }

  async function send(path: string, payload: unknown): Promise<void> {
    const next = await act(() => ctx.api.post<DomainsView>(`/api/security/domains${path}`, payload));
    if (next) draw(next);
  }

  async function patch(payload: { domain: string; [key: string]: unknown }): Promise<void> {
    const next = await act(() => ctx.api.patch<DomainsView>("/api/security/domains", payload));
    if (next) draw(next);
  }

  // ---- One domain ----------------------------------------------------------------

  function details(one: ServerDomain): HTMLElement {
    const steps = domainSteps(one, Boolean(view.ways.tunnel));
    const needsRecord = one.enabled && one.state !== "live" && ["name", "record", "none"].includes(one.dns.stop) && one.record;
    return h(
      "div",
      { class: "sec-domain-detail" },
      h(
        "ol",
        { class: "sec-steps" },
        ...steps.map((step) =>
          h(
            "li",
            { class: `is-${step.state}` },
            h("span", { class: "sec-step-icon", ariaHidden: true }, step.state === "done" ? iconSvg("check", 13) : step.state === "stop" ? iconSvg("warning", 13) : null),
            h("span", {}, step.label, h("span", { class: "sr-only" }, step.state === "done" ? " (done)" : step.state === "stop" ? " (stops here)" : " (later)")),
          ),
        ),
      ),
      one.detail ? h("p", { class: "small" }, one.detail) : null,
      needsRecord
        ? h(
            "div",
            { class: "sec-record" },
            h("p", { class: "small muted" }, view.cloudflare ? "RAST can make this record at Cloudflare, or make it yourself:" : "Make this record where the domain's DNS is:"),
            h(
              "div",
              { class: "sec-record-row" },
              h("span", {}, h("span", { class: "small muted" }, "Type "), h("strong", {}, one.record!.kind)),
              h("span", {}, h("span", { class: "small muted" }, "Name "), codeValue(one.record!.name)),
              h("span", {}, h("span", { class: "small muted" }, "Value "), codeValue(one.record!.value)),
            ),
          )
        : null,
      h(
        "div",
        { class: "syn-item-actions" },
        needsRecord && view.cloudflare ? toolButton("Make the record", () => void makeRecord(one.domain), { primary: true }) : null,
        needsRecord && !view.cloudflare ? toolButton("Let RAST make records", () => openToken()) : null,
        toolButton("Change", () => openEdit(one)),
        toolButton(one.enabled ? "Turn off" : "Turn on", () => void patch({ domain: one.domain, enabled: !one.enabled })),
        toolButton("Check now", () => void send("/check", { domain: one.domain })),
        toolButton("Remove", () => void removeDomain(one)),
        one.checkedAt ? h("span", { class: "small muted" }, `Checked ${relativeTime(one.checkedAt)}`) : null,
      ),
    );
  }

  async function makeRecord(domain: string): Promise<void> {
    const next = await act(() => ctx.api.post<DomainsView>("/api/security/domains/record", { domain }));
    if (!next) return;
    ctx.toast.success(next.made ? "The DNS record is made. RAST checks the domain now." : "The DNS record was there already.");
    draw(next);
  }

  async function removeDomain(one: ServerDomain): Promise<void> {
    const ok = await confirmDialog({
      title: `Remove ${one.domain}`,
      message: `The address stops opening ${one.label}. The program keeps running, and the DNS record stays where it is.`,
      confirmLabel: "Remove",
      danger: true,
      within: ctx.root,
    });
    if (ok) await send("/remove", { domain: one.domain });
  }

  function row(one: ServerDomain): HTMLElement {
    const status = domainStatus(one);
    return expandRow({
      icon: h("span", { class: "sec-domain-icon" }, iconSvg("network", 18)),
      title: [
        one.state === "live" && one.enabled ? h("a", { href: url(one), target: "_blank", rel: "noopener", class: "sec-domain-name" }, one.domain) : h("span", { class: "sec-domain-name" }, one.domain),
        h("span", { class: "sec-domain-status" }, h("span", { class: `syn-dot is-${status.tone}` }), status.text),
      ],
      subtitle: [`${one.label} · port ${one.port} · ${whoWords(one.who)}`],
      detail: () => details(one),
      open: open.has(one.domain),
      onToggle: (now) => (now ? open.add(one.domain) : open.delete(one.domain)),
    });
  }

  // ---- The page ------------------------------------------------------------------

  function draw(next: DomainsView): void {
    view = next;
    const state = JSON.stringify([next, [...open]]);
    if (state === shown) return;
    shown = state;
    const focus = document.activeElement?.closest<HTMLElement>("[data-domain]")?.dataset.domain;
    top.replaceChildren(
      ...[
        hint("Give a program of this server a name of its own, such as notes.example.com. RAST passes visitors on to it, so no port has to be open."),
        hasWay()
          ? null
          : banner({
              kind: "info",
              title: "How do visitors reach this server?",
              message: "RAST found no Cloudflare Tunnel here. With one, any domain works without an open port. A server with an internet address of its own can use that.",
              action: toolButton("Set the address", () => openAddress()),
            }),
        hasWay() && !view.listening ? banner({ kind: "warn", title: "RAST's listener for domains is off", message: "Set apps_bind in /etc/rast/rast.toml and restart RAST." }) : null,
        toolbar(toolButton("Add domain", () => openAdd(), { primary: true })),
      ].filter((node): node is HTMLElement => node !== null),
    );
    const rows = view.domains.map((one) => {
      const el = row(one);
      el.dataset.domain = one.domain;
      return el;
    });
    const kinds: Record<string, string> = { rast: "RAST itself", app: "Web app", tunnel: "Rule in the tunnel" };
    const { tunnel } = view;
    const others = panelSection(
      `Looked after elsewhere (${view.others.length})`,
      [
        h("p", { class: "syn-hint sec-ports-note" }, "These names lead somewhere already. RAST shows them and leaves them as they are."),
        h(
          "div",
          { class: "syn-table-wrap" },
          h(
            "table",
            { class: "syn-table" },
            h("thead", {}, h("tr", {}, h("th", {}, "Domain"), h("th", {}, "Leads to"), h("th", {}, "Kept in"))),
            h("tbody", {}, ...view.others.map((other) => h("tr", {}, h("td", {}, other.domain), h("td", { class: "small" }, other.to), h("td", { class: "small muted" }, kinds[other.kind] ?? other.kind)))),
          ),
        ),
      ],
      { collapsible: true, open: body.querySelector<HTMLDetailsElement>("details[data-others]")?.open ?? false },
    );
    others.dataset.others = "";
    body.replaceChildren(
      ...[
        panelSection("Your domains", [rows.length ? h("div", { class: "syn-list", role: "list" }, ...rows) : emptyList("No domain yet. Add one to open a program by name.")]),
        view.others.length ? others : null,
        panelSection("Cloudflare", [
          valueRow("Tunnel", tunnel ? (tunnel.connected ? (tunnel.passes ? "Connected, new names reach RAST" : `Connected, other names go to ${tunnel.others || "another service"}`) : "Not connected now") : "None found on this server"),
          valueRow(
            "DNS records",
            view.cloudflare ? "RAST makes them for you" : "You make them yourself",
            toolButton(view.cloudflare ? "Change" : "Let RAST make them", () => openToken()),
          ),
          tunnel && !tunnel.passes ? hint("For new names to work, let the tunnel's last rule lead to RAST's listener for domains instead.") : null,
        ]),
      ].filter((node): node is HTMLElement => node !== null),
    );
    if (focus) body.querySelector<HTMLElement>(`[data-domain="${CSS.escape(focus)}"] .syn-item-head`)?.focus({ preventScroll: true });
  }

  // ---- Dialogs -------------------------------------------------------------------

  const field = (label: string, control: HTMLElement): HTMLElement => h("label", { class: "syn-field" }, h("span", { class: "syn-field-label" }, label), h("span", { class: "syn-field-control" }, control));

  /** The program a domain opens: one that runs, or a port of one's own. */
  function programPicker(current: { port: number; label: string } | null, onChange: () => void): { el: HTMLElement; read: () => { port: number; label: string } | null } {
    const known = [...view.programs];
    if (current && !known.some((program) => program.port === current.port)) known.unshift({ port: current.port, name: current.label, local: true });
    const select = h(
      "select",
      { class: "select", ariaLabel: "Program" },
      ...known.map((program) => h("option", { value: String(program.port) }, `${program.name} (port ${program.port})`)),
      h("option", { value: "own" }, "My own port number"),
    ) as HTMLSelectElement;
    if (current) select.value = String(current.port);
    const number = h("input", { class: "input syn-number", type: "text", inputMode: "numeric", placeholder: "1–65535", autocomplete: "off" }) as HTMLInputElement;
    const name = h("input", { class: "input", type: "text", placeholder: "What it is", autocomplete: "off" }) as HTMLInputElement;
    const own = h("div", {}, field("Port", number), field("Name", name));
    const sync = (): void => {
      own.hidden = select.value !== "own";
      onChange();
    };
    select.addEventListener("change", sync);
    number.addEventListener("input", onChange);
    own.hidden = select.value !== "own";
    return {
      el: h("div", {}, field("Opens", select), own),
      read: () => {
        if (select.value === "own") {
          const port = portNumber(number.value);
          return port ? { port, label: name.value.trim() || `Port ${port}` } : null;
        }
        const program = known.find((entry) => String(entry.port) === select.value);
        return program ? { port: program.port, label: program.name } : null;
      },
    };
  }

  const whoPicker = (value: Who): { el: HTMLElement; value: () => Who } => {
    const group = radioGroup({ name: `sec-domain-who-${Math.random().toString(36).slice(2)}`, value, choices: WHO });
    return { el: h("fieldset", { class: "sec-access" }, h("legend", {}, "Who may open it"), group.el), value: () => group.value() as Who };
  };

  const openAdd = sharedDialog(ctx, "domain-add", addDialog);
  const openToken = sharedDialog(ctx, "domain-records", tokenDialog);
  const openAddress = sharedDialog(ctx, "domain-address", addressDialog);
  const openEdit = sharedDialog(ctx, "domain-edit", editDialog, (one) => ({ domain: one.domain }), ({ domain }) => view.domains.find((one) => one.domain === domain));

  function addDialog(): void {
    const name = h("input", { class: "input", type: "text", placeholder: "notes.example.com", autocomplete: "off", spellcheck: false, inputMode: "url" }) as HTMLInputElement;
    const zonesBox = h("div", { class: "sec-zones" });
    let zones: string[] = [];
    const makeRecordBox = h("input", { type: "checkbox", class: "syn-checkbox" }) as HTMLInputElement;
    makeRecordBox.checked = true;
    const recordOption = h("div", { class: "syn-option" }, h("label", { class: "syn-check" }, makeRecordBox, h("span", {}, "Make its DNS record at Cloudflare")), h("p", { class: "syn-hint is-under" }, "RAST only adds a record. One that is there stays as it is."));
    const error = h("p", { class: "small sec-warn", role: "alert" });
    const sync = (): void => {
      error.textContent = "";
      recordOption.hidden = !view.cloudflare;
      const typed = typedDomain(name.value);
      zonesBox.replaceChildren(
        ...(zones.length && !zoneOf(typed, zones)
          ? [
              h("span", { class: "small muted" }, "Yours:"),
              ...zones.slice(0, 6).map((zone) =>
                h(
                  "button",
                  {
                    class: "syn-link",
                    type: "button",
                    onClick: () => {
                      const front = typed.split(".")[0] ?? "";
                      name.value = front ? `${front}.${zone}` : zone;
                      name.focus();
                      if (!front) name.setSelectionRange(0, 0);
                      sync();
                    },
                  },
                  zone,
                ),
              ),
            ]
          : []),
      );
    };
    name.addEventListener("input", sync);
    const program = programPicker(null, sync);
    const who = whoPicker(view.rast ? "accounts" : "network");
    sync();
    void ctx.api.get<{ zones: string[] }>("/api/security/domains/zones").then(
      (found) => {
        zones = found.zones;
        sync();
      },
      () => undefined,
    );
    modal({
      title: "Add domain",
      within: ctx.root,
      body: h("div", { class: "sec-dialog" }, field("Domain", name), zonesBox, program.el, who.el, recordOption, error),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Add",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            error.textContent = "";
            const domain = typedDomain(name.value);
            const target = program.read();
            if (!domain.includes(".")) {
              error.textContent = "Type the whole name, such as notes.example.com.";
              name.focus();
              return;
            }
            if (!target) {
              error.textContent = "Type a port number from 1 to 65535.";
              return;
            }
            try {
              const next = await ctx.api.post<DomainsView>("/api/security/domains", { domain, ...target, who: who.value() });
              open.add(domain);
              draw(next);
              close();
              if (view.cloudflare && makeRecordBox.checked) await makeRecord(domain);
            } catch (err) {
              error.textContent = apiErrorMessage(err);
            }
          },
        },
      ],
    });
    window.setTimeout(() => name.focus(), 50);
  }

  function editDialog(one: ServerDomain): void {
    const program = programPicker({ port: one.port, label: one.label }, () => undefined);
    const who = whoPicker(one.who);
    const error = h("p", { class: "small sec-warn", role: "alert" });
    modal({
      title: one.domain,
      within: ctx.root,
      body: h("div", { class: "sec-dialog" }, program.el, who.el, error),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Save",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            error.textContent = "";
            const target = program.read();
            if (!target) {
              error.textContent = "Type a port number from 1 to 65535.";
              return;
            }
            const moved = target.port !== one.port;
            try {
              draw(await ctx.api.patch<DomainsView>("/api/security/domains", { domain: one.domain, who: who.value(), ...(moved ? target : {}) }));
              close();
            } catch (err) {
              error.textContent = apiErrorMessage(err);
            }
          },
        },
      ],
    });
  }

  function tokenDialog(): void {
    const token = h("input", { class: "input", type: "password", placeholder: view.cloudflare ? "A new token" : "Paste the token", autocomplete: "off" }) as HTMLInputElement;
    const error = h("p", { class: "small sec-warn", role: "alert" });
    const save = async (value: string, close: () => void): Promise<void> => {
      error.textContent = "";
      try {
        draw(await ctx.api.post<DomainsView>("/api/security/domains/cloudflare", { token: value }));
        ctx.toast.success(value ? "RAST can make DNS records now." : "RAST forgot the token.");
        close();
      } catch (err) {
        error.textContent = apiErrorMessage(err);
      }
    };
    modal({
      title: "DNS records at Cloudflare",
      within: ctx.root,
      body: h(
        "div",
        { class: "sec-dialog" },
        h("p", {}, "With a token, RAST adds the DNS record of a new domain by itself. It only adds records and leaves the ones you have as they are."),
        h(
          "ol",
          { class: "sec-howto small" },
          h("li", {}, "Open ", h("a", { href: TOKEN_PAGE, target: "_blank", rel: "noopener" }, "Cloudflare's API tokens"), " and choose Create Token, then Edit zone DNS."),
          h("li", {}, "Under Zone Resources choose the domains RAST may use, then create it."),
          h("li", {}, "Paste the token here. RAST keeps it encrypted."),
        ),
        field("Token", token),
        error,
      ),
      actions: [
        ...(view.cloudflare ? [{ label: "Forget the token", variant: "ghost" as const, keepOpen: true, onClick: (close: () => void) => save("", close) }] : []),
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Save",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            if (!token.value.trim()) {
              error.textContent = "Paste the token first.";
              return;
            }
            await save(token.value.trim(), close);
          },
        },
      ],
    });
    window.setTimeout(() => token.focus(), 50);
  }

  function addressDialog(): void {
    const address = h("input", { class: "input", type: "text", placeholder: "203.0.113.7", autocomplete: "off", value: view.ways.address ?? "" }) as HTMLInputElement;
    const error = h("p", { class: "small sec-warn", role: "alert" });
    modal({
      title: "This server's internet address",
      within: ctx.root,
      body: h("div", { class: "sec-dialog" }, h("p", { class: "small muted" }, "A web server on this machine (Caddy, nginx) has to answer on ports 80 and 443 there, hand names it does not know to RAST, and get their certificates."), field("Address", address), error),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Save",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            error.textContent = "";
            try {
              await ctx.api.put("/api/studio/domains", { ways: { address: address.value.trim() } });
              await load();
              close();
            } catch (err) {
              error.textContent = apiErrorMessage(err);
            }
          },
        },
      ],
    });
  }

  // ---- Live ----------------------------------------------------------------------

  async function load(): Promise<void> {
    try {
      const next = await ctx.api.get<DomainsView>("/api/security/domains");
      if (!stopped) draw(next);
    } catch {
      /* the page keeps its last look; the next one comes soon */
    }
  }

  draw(view);
  const realtime = getRealtime(ctx.events);
  const soon = debounceTask(() => void load(), 300);
  const poll = window.setInterval(() => {
    if (document.visibilityState === "visible") void load();
  }, POLL_MS);
  const stops = [
    realtime.on<{ part?: string }>("security.changed", (data) => {
      if (data?.part === "domains" || data?.part === "ports") soon.run();
    }),
    realtime.on("studio.changed", () => soon.run()),
    realtime.onResync(() => soon.run()),
  ];
  return () => {
    stopped = true;
    window.clearInterval(poll);
    soon.cancel();
    for (const stop of stops) stop();
  };
}
