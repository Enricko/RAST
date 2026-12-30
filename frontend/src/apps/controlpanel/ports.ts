// Control Panel → Security → Ports: every port in use with the program
// behind it and who can reach it (GET /api/security/ports). A row's buttons
// say who may use the port; the server writes the firewall rules, or closes
// a container's port, and every change asks "Still connected?" (guard.ts).

import { sharedDialog } from "../../core/shared-dialog";
import { apiErrorMessage } from "../../core/api";
import { banner } from "../../core/components";
import { h } from "../../core/dom";
import { formatDateTime, formatTime } from "../../core/format";
import { debounceTask, getRealtime } from "../../core/realtime";
import { confirmDialog, modal } from "../../core/ui";
import { helperBanner } from "./firewall";
import { installBox, jobTracker } from "./installer";
import { checkOption, emptyList, hint, liveLabel, panelSection, toolbar, toolButton } from "./panel";
import {
  everyoneHint,
  groupPorts,
  networkHint,
  NOBODY,
  normal,
  portNumber,
  reachable,
  sameAccess,
  secondQuestion,
  SERVICES,
  whoLabel,
  whoSentence,
  type Access,
  type PortsReport,
  type PortView,
} from "./ports-logic";
import type { PanelContext } from "./security";

const POLL_MS = 10_000;

interface Preview {
  preview: { commands: string[]; you: boolean };
}

export async function renderPortsPanel(p: PanelContext): Promise<() => void> {
  const { ctx, host, actions } = p;
  let view = await ctx.api.get<PortsReport>("/api/security/ports");
  let stopped = false;
  let loading = false;
  let shown = "";
  const live = liveLabel();
  actions.replaceChildren(live);
  const top = h("div", { class: "sec-ports-top" });
  const lists = h("div", { class: "syn-body" });
  host.append(top, lists);
  const jobs = jobTracker(p, () => void load(true));

  // ---- The list ----------------------------------------------------------------

  const keyOf = (port: Pick<PortView, "proto" | "port">): string => `${port.proto}/${port.port}`;

  function row(port: PortView): HTMLElement {
    const facts = [
      `${port.port} ${port.proto.toUpperCase()}`,
      port.docker ? "Docker container" : port.program && port.program !== port.name ? port.program : "",
      port.onlyTailscale ? "answers on Tailscale only" : "",
      port.local && port.ruled ? "the firewall has a rule for it" : "",
    ].filter(Boolean);
    const open = port.local || !port.listening ? port.ruled : reachable(port);
    const who = port.local ? "Only this server" : whoLabel(port.access, port.others.length);
    const changeable = !port.fixed;
    const label = `${port.name}, port ${port.port}`;
    return h(
      "li",
      { class: "sec-port", dataset: { port: keyOf(port) } },
      h("span", { class: "sec-port-main" }, h("span", { class: "sec-port-name" }, port.name), h("span", { class: "small muted" }, facts.join(" · "))),
      h(
        "span",
        { class: "sec-port-who", title: port.others.length ? `Also ${port.others.map((other) => other.from).join(", ")}` : port.fixed ?? "" },
        h("span", { class: `syn-dot is-${port.access.everyone && !port.local && !port.care ? "warn" : open && !port.local ? "ok" : "off"}` }),
        h("span", {}, who),
      ),
      h(
        "span",
        { class: "sec-port-actions" },
        changeable && open && !port.local ? h("button", { class: "btn btn-sm", type: "button", ariaLabel: `Change who may use ${label}`, onClick: () => accessDialog(port) }, "Change") : null,
        changeable
          ? open
            ? h("button", { class: "btn btn-sm", type: "button", ariaLabel: `Close ${label}`, onClick: () => void closePort(port) }, port.listening && !port.local ? "Close" : "Remove rule")
            : h("button", { class: "btn btn-sm", type: "button", ariaLabel: `Open ${label}`, onClick: () => accessDialog(port, { network: true, tailscale: Boolean(view.net.tailscale), everyone: false }) }, "Open")
          : null,
      ),
    );
  }

  const list = (ports: PortView[]): HTMLElement => h("ul", { class: "sec-ports" }, ...ports.map(row));

  function drawTop(): void {
    const parts: Array<Node | null> = [];
    if (!view.helper) {
      top.replaceChildren(helperBanner({ helperError: view.helperError }));
      return;
    }
    if (view.firewall === "none") {
      parts.push(
        banner({ kind: "warn", title: "This server has no firewall", message: "Install it to open and close ports here. It stays off until you turn it on." }),
        installBox(p, jobs, { component: "ufw", label: "Install firewall", jobId: view.installing, onStarted: () => void load(true) }),
      );
    } else if (view.firewall === "ufwOff") {
      parts.push(
        banner({
          kind: "warn",
          title: "The firewall is off",
          message: "Every port below is open. Turn the firewall on to choose who may use them.",
          action: toolButton("Turn on", () => p.open("security", "firewall"), { primary: true }),
        }),
      );
    } else if (view.firewall === "other") {
      parts.push(banner({ kind: "info", title: "Another firewall runs this server's ports", message: "RAST lists the ports and leaves that firewall alone. Advanced shows its rules." }));
    } else {
      parts.push(
        hint("Each program that waits for visitors has a port. Choose here who may use it; everybody else is turned away."),
        toolbar(toolButton("Open a port", () => openNew(), { primary: true })),
      );
    }
    top.replaceChildren(...parts.filter((part): part is Node => part !== null));
  }

  function draw(next: PortsReport): void {
    view = next;
    live.lastChild!.textContent = `Live · ${formatTime(next.checkedAt)}`;
    live.title = `Updates by itself. Last look: ${formatDateTime(next.checkedAt)}`;
    const state = JSON.stringify([next.ports, next.firewall, next.helper, next.helperError, next.installing, next.net]);
    if (state === shown) return;
    shown = state;
    // A redraw keeps the keyboard where it was.
    const held = document.activeElement?.closest<HTMLElement>("[data-port]")?.dataset.port;
    const heldAt = held ? [...document.activeElement!.parentElement!.children].indexOf(document.activeElement!) : -1;
    const folded = new Map([...lists.querySelectorAll<HTMLDetailsElement>("details[data-group]")].map((el) => [el.dataset.group, el.open]));
    drawTop();
    if (!next.helper) {
      lists.replaceChildren();
      return;
    }
    const groups = groupPorts(next.ports);
    const fold = (id: string, title: string, ports: PortView[], note: string): HTMLElement | null => {
      if (!ports.length) return null;
      const el = panelSection(title, [h("p", { class: "syn-hint sec-ports-note" }, note), list(ports)], { collapsible: true, open: folded.get(id) ?? false });
      el.dataset.group = id;
      return el;
    };
    const passing = next.ports.filter((port) => port.passing).length;
    lists.replaceChildren(
      ...[
        panelSection("Open", [groups.open.length ? list(groups.open) : emptyList("Every port is closed.")]),
        groups.closed.length ? panelSection("Closed", [list(groups.closed)]) : null,
        groups.idle.length ? panelSection("Open, with no program behind them", [list(groups.idle)]) : null,
        fold("local", `Only this server (${groups.local.length})`, groups.local, "These programs answer this server alone, for example a database that an app here uses."),
        passing ? hint(passing === 1 ? "One more port is a passing one, for traffic a program sends out." : `${passing} more ports are passing ones, for traffic that programs send out.`) : null,
      ].filter((node): node is HTMLElement => node !== null),
    );
    if (held && heldAt >= 0) {
      const again = lists.querySelector(`[data-port="${CSS.escape(held)}"] .sec-port-actions`)?.children[heldAt];
      if (again instanceof HTMLElement) again.focus({ preventScroll: true });
    }
  }

  // ---- Changing ----------------------------------------------------------------

  type Change = { proto: string; port: number; name: string; access: Access; dropOthers: boolean };

  /** Asks again where a change can shut people out, then makes it. */
  async function change(body: Change, before: PortView | undefined): Promise<boolean> {
    const { preview } = await ctx.api.post<Preview>("/api/security/ports/access", { ...body, preview: true });
    const question = secondQuestion({
      care: before?.care ?? null,
      name: body.name || `port ${body.port}`,
      before: before?.access ?? NOBODY,
      after: body.access,
      you: preview.you,
    });
    if (question) {
      const sure = await confirmDialog({
        title: before?.care === "ssh" ? "Change who may use SSH?" : "Is this your own way in?",
        message: `${question} Without an answer from you within a minute, RAST puts the old rules back.`,
        confirmLabel: "Change",
        danger: true,
        within: ctx.root,
      });
      if (!sure) return false;
    }
    draw(await ctx.api.post<PortsReport>("/api/security/ports/access", body));
    return true;
  }

  async function closePort(port: PortView): Promise<void> {
    const extra = port.others.length ? ` ${port.others.map((other) => other.from).join(", ")} lose access too.` : "";
    const ok = await confirmDialog({
      title: port.listening && !port.local ? `Close ${port.name}` : `Remove the rule for ${port.name}`,
      message:
        port.listening && !port.local
          ? `Port ${port.port} is then open to nobody but this server.${extra} The program itself keeps running.`
          : `No program answers other machines on port ${port.port} now, so nothing stops working.${extra}`,
      confirmLabel: port.listening && !port.local ? "Close" : "Remove",
      within: ctx.root,
    });
    if (!ok) return;
    try {
      await change({ proto: port.proto, port: port.port, name: port.name, access: NOBODY, dropOthers: true }, port);
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  /** The boxes "My network", "Tailscale" and "Everyone". */
  function accessPicker(start: Access, portNow: () => number | null, onChange: () => void): { el: HTMLElement; value: () => Access; refresh: () => void } {
    const { net } = view;
    const network = checkOption({ label: "My network", hint: networkHint(net), checked: start.network || start.everyone });
    const tailscale = checkOption({ label: "Tailscale", hint: "Your devices on Tailscale, wherever they are.", checked: start.tailscale || start.everyone });
    const everyone = checkOption({ label: "Everyone", hint: h("span", {}), checked: start.everyone });
    const everyoneNote = everyone.el.querySelector(".syn-hint")!;
    const result = h("p", { class: "sec-access-result", role: "status" });
    const value = (): Access =>
      normal({
        network: net.lan.length > 0 && network.input.checked,
        tailscale: Boolean(net.tailscale) && tailscale.input.checked,
        everyone: everyone.input.checked,
      });
    const refresh = (): void => {
      for (const option of [network, tailscale]) {
        option.input.disabled = everyone.input.checked;
        option.el.classList.toggle("is-disabled", everyone.input.checked);
        if (everyone.input.checked) option.input.checked = true;
      }
      everyoneNote.textContent = everyoneHint(net, portNow());
      result.textContent = `Open to ${whoSentence(value())}.`;
    };
    const el = h("fieldset", { class: "sec-access" }, h("legend", {}, "Who may use it"), net.lan.length ? network.el : null, net.tailscale ? tailscale.el : null, everyone.el, result);
    el.addEventListener("change", () => {
      refresh();
      onChange();
    });
    refresh();
    return { el, value, refresh };
  }

  /** "Show the commands": what RAST is about to run. */
  function commandsBox(read: () => Change | null): { el: HTMLElement; refresh: () => void } {
    const code = h("pre", { class: "sec-commands" });
    const el = h("details", { class: "sec-commands-box" }, h("summary", { class: "small" }, "Show the commands"), code) as HTMLDetailsElement;
    let turn = 0;
    const refresh = (): void => {
      if (!el.open) return;
      const body = read();
      const mine = ++turn;
      if (!body) {
        code.textContent = "Choose a port first.";
        return;
      }
      ctx.api.post<Preview>("/api/security/ports/access", { ...body, preview: true }).then(
        ({ preview }) => {
          if (mine === turn) code.textContent = preview.commands.join("\n") || "Nothing to change.";
        },
        (error) => {
          if (mine === turn) code.textContent = apiErrorMessage(error);
        },
      );
    };
    el.addEventListener("toggle", refresh);
    return { el, refresh };
  }

  function accessDialog(port: PortView, start: Access = port.access): void {
    const drop = checkOption({ label: `Also close it for ${port.others.map((other) => other.from).join(", ")}`, hint: port.others.map((other) => other.comment).filter(Boolean).join(", ") || undefined });
    const read = (): Change => ({ proto: port.proto, port: port.port, name: port.name, access: picker.value(), dropOthers: port.others.length > 0 && drop.input.checked });
    const picker = accessPicker(start, () => port.port, () => commands.refresh());
    const commands = commandsBox(read);
    drop.input.addEventListener("change", () => commands.refresh());
    const error = h("p", { class: "small sec-warn", role: "alert" });
    modal({
      title: `Who may use ${port.name}?`,
      within: ctx.root,
      body: h(
        "div",
        { class: "sec-dialog" },
        h("p", { class: "small muted" }, `Port ${port.port} ${port.proto.toUpperCase()}${port.docker ? ", opened by a Docker container" : ""}${port.onlyTailscale ? ". The program answers on Tailscale only, whatever you choose here" : ""}.`),
        picker.el,
        port.others.length ? drop.el : null,
        commands.el,
        error,
      ),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Save",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            error.textContent = "";
            const body = read();
            if (sameAccess(body.access, port.allowed, view.net) && !body.dropOthers) return close();
            try {
              if (await change(body, port)) close();
            } catch (err) {
              error.textContent = apiErrorMessage(err);
            }
          },
        },
      ],
    });
  }

  const openNew = sharedDialog(ctx, "port-open", openDialog);

  function openDialog(): void {
    const closed = view.ports.filter((port) => port.listening && !port.passing && !port.fixed && !reachable(port));
    const group = (label: string, options: HTMLElement[]): HTMLElement => {
      const el = h("optgroup", {}, ...options) as HTMLOptGroupElement;
      el.label = label;
      return el;
    };
    const service = h(
      "select",
      { class: "select", ariaLabel: "Service" },
      closed.length ? group("Running here, closed", closed.map((port) => h("option", { value: `run:${keyOf(port)}` }, `${port.name} (${port.port})`))) : null,
      group("Services", SERVICES.map((entry) => h("option", { value: entry.id }, `${entry.name} (${entry.port})`))),
      group("Other", [h("option", { value: "own" }, "My own port number")]),
    ) as HTMLSelectElement;
    const number = h("input", { class: "input syn-number", type: "text", inputMode: "numeric", placeholder: "1–65535", autocomplete: "off" }) as HTMLInputElement;
    const proto = h("select", { class: "select" }, h("option", { value: "tcp" }, "TCP"), h("option", { value: "udp" }, "UDP")) as HTMLSelectElement;
    const name = h("input", { class: "input", type: "text", placeholder: "What it is for", autocomplete: "off" }) as HTMLInputElement;
    name.maxLength = 60;
    const field = (label: string, control: HTMLElement): HTMLElement => h("label", { class: "syn-field" }, h("span", { class: "syn-field-label" }, label), h("span", { class: "syn-field-control" }, control));
    const own = h("div", {}, field("Port", number), field("Protocol", proto), field("Name", name));
    const note = h("p", { class: "small muted", role: "status" });
    const error = h("p", { class: "small sec-warn", role: "alert" });

    const chosen = (): { proto: string; port: number; name: string } | null => {
      if (service.value === "own") {
        const port = portNumber(number.value);
        return port ? { proto: proto.value, port, name: name.value.trim() } : null;
      }
      if (service.value.startsWith("run:")) {
        const found = closed.find((port) => `run:${keyOf(port)}` === service.value);
        return found ? { proto: found.proto, port: found.port, name: found.name } : null;
      }
      const preset = SERVICES.find((entry) => entry.id === service.value);
      return preset ? { proto: preset.proto, port: preset.port, name: preset.name } : null;
    };
    const existing = (): PortView | undefined => {
      const want = chosen();
      return want ? view.ports.find((port) => port.port === want.port && port.proto === want.proto) : undefined;
    };
    const read = (): Change | null => {
      const want = chosen();
      return want ? { ...want, access: picker.value(), dropOthers: false } : null;
    };
    const picker = accessPicker({ network: true, tailscale: Boolean(view.net.tailscale), everyone: false }, () => chosen()?.port ?? null, () => commands.refresh());
    const commands = commandsBox(read);
    const sync = (): void => {
      own.hidden = service.value !== "own";
      const found = existing();
      const want = chosen();
      note.textContent = !want
        ? ""
        : !found
          ? "No program answers on this port yet. The rule waits for it."
          : found.local
            ? `${found.name} answers this server alone, so other machines get no answer until the program listens for them.`
            : reachable(found)
              ? `${found.name} is open to ${whoSentence(found.access)} now.`
              : `${found.name} is running and closed now.`;
      picker.refresh();
      commands.refresh();
    };
    for (const input of [service, number, proto]) {
      input.addEventListener("input", sync);
      input.addEventListener("change", sync);
    }
    sync();
    modal({
      title: "Open a port",
      within: ctx.root,
      body: h("div", { class: "sec-dialog" }, field("Service", service), own, note, picker.el, commands.el, error),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Open",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            error.textContent = "";
            const body = read();
            if (!body) {
              error.textContent = "Type a port number from 1 to 65535.";
              number.focus();
              return;
            }
            const { access } = body;
            if (!access.network && !access.tailscale && !access.everyone) {
              error.textContent = "Choose who may use it.";
              return;
            }
            try {
              if (await change(body, existing())) close();
            } catch (err) {
              error.textContent = apiErrorMessage(err);
            }
          },
        },
      ],
    });
  }

  // ---- Live --------------------------------------------------------------------

  async function load(fresh = false): Promise<void> {
    if (loading || stopped) return;
    loading = true;
    try {
      const next = await ctx.api.get<PortsReport>("/api/security/ports", fresh ? { fresh: 1 } : undefined);
      if (!stopped) draw(next);
    } catch {
      /* the page keeps its last look; the next one comes soon */
    } finally {
      loading = false;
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
      if (!data || data.part === "ports" || data.part === "firewall" || data.part === "guard") soon.run();
    }),
    realtime.on("docker.changed", () => soon.run()),
    realtime.onResync(() => soon.run()),
  ];
  return () => {
    stopped = true;
    window.clearInterval(poll);
    soon.cancel();
    jobs.stop();
    for (const stop of stops) stop();
  };
}
