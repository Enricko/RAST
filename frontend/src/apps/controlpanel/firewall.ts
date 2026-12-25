// Control Panel → Security → Firewall and Protection. Firewall reads the
// report the root helper makes (GET /api/security/firewall): ufw and its
// rules (Create / Delete change them; Install adds ufw), packets refused in
// the last 24 hours and the ports open to other machines. The iptables and
// fail2ban tabs read the same report (iptables.ts, fail2ban.ts). Protection
// holds Auto Block (addresses that keep failing to sign in to RAST).
// Everything is live: pages look again every 15 seconds while visible and at
// once on `security.changed`, and open dialogs redraw with them.

import { apiErrorMessage } from "../../core/api";
import { badge, banner, codeValue, type Tone } from "../../core/components";
import { h } from "../../core/dom";
import { formatCount, formatDateTime, formatTime, relativeTime } from "../../core/format";
import { debounceTask, getRealtime } from "../../core/realtime";
import { confirmDialog, modal } from "../../core/ui";
import { installBox, jobTracker } from "./installer";
import {
  applyBar,
  checkOption,
  emptyList,
  hint,
  liveLabel,
  numberField,
  panelSection,
  toolbar,
  toolButton,
  valueRow,
} from "./panel";
import type { PanelContext, PolicyView } from "./security";

/** How often an open tab asks again. */
const POLL_MS = 15_000;

export interface Count {
  value: string;
  count: number;
}

interface AddedRule {
  spec: string;
  action: string;
  direction: string;
  route: boolean;
  interface: string | null;
  from: string;
  to: string;
  port: string | null;
  proto: string | null;
  app: string | null;
  comment: string | null;
}

interface Ufw {
  active: boolean;
  logging: string | null;
  incoming: string | null;
  outgoing: string | null;
  routed: string | null;
  rules: Array<{ to: string; action: string; from: string; comment: string | null; v6: boolean }>;
  added: AddedRule[];
  error?: string;
}

export interface IptRule {
  spec: string;
  target: string | null;
  jump: boolean;
  protocol: string | null;
  source: string | null;
  destination: string | null;
  inInterface: string | null;
  outInterface: string | null;
  ports: string | null;
  sourcePorts: string | null;
  states: string | null;
  comment: string | null;
  extra: string[];
}

export interface IptChain {
  name: string;
  policy: string | null;
  builtin: boolean;
  owner: string | null;
  rules: IptRule[];
  references: number;
}

export interface Iptables {
  policies: Record<string, string>;
  rules: number;
  chains: number;
  raw: string;
  filter: IptChain[];
  nat: IptChain[];
  natRaw: string;
}

export interface Fail2banSettings {
  ssh: boolean;
  maxRetry: number;
  findMinutes: number;
  banMinutes: number;
  ignore: string[];
}

export interface Jail {
  name: string;
  currentlyFailed: number;
  totalFailed: number;
  currentlyBanned: number;
  totalBanned: number;
  banned: string[];
  bannedMore: number;
  bantime: number | null;
  findtime: number | null;
  maxretry: number | null;
  ignoreip: string[];
}

interface BlockedPacket {
  ts: number;
  label: string;
  iface: string | null;
  src: string | null;
  proto: string | null;
  port: number | null;
}

interface Blocked {
  total: number;
  hours: Array<{ ts: number; count: number }>;
  sources: Count[];
  ports: Count[];
  recent: BlockedPacket[];
}

interface Listener {
  proto: string;
  port: number;
  addresses: string[];
  process: string | null;
  exposure: "open" | "limited" | "blocked" | null;
  exposureDetail: string | null;
}

export interface FirewallReport {
  checkedAt: number;
  helper: boolean;
  helperError?: string;
  backend: string | null;
  active: boolean;
  ufw: Ufw | null;
  firewalld: { running: boolean; zone: string | null; detail: string } | null;
  iptables: Iptables | null;
  ip6tables: Iptables | null;
  nftables: string | null;
  fail2ban: { installed: boolean; running: boolean; enabled: boolean | null; jails: Jail[]; settings: Fail2banSettings; managed: boolean };
  blocked: Blocked | null;
  ssh: { total: number; sources: Count[] } | null;
  ports: Listener[];
  localPorts: number;
  truncated: boolean;
  /** Server components installing now (their job ids). */
  installing?: { fail2ban: string | null; ufw: string | null };
}

interface BlockEntry {
  value: string;
  addedAt: number;
  expiresAt: number | null;
  source: string;
  note: string;
  addedBy: string | null;
}

interface BlockLists {
  blocked: BlockEntry[];
  allow: BlockEntry[];
}

export const plural = (n: number, one: string, many = `${one}s`): string => `${formatCount(n)} ${n === 1 ? one : many}`;

/**
 * The live firewall report for one tab: first load, a poll while visible,
 * `security.changed` and resyncs. `draw` runs on every new report.
 */
export async function liveReport(
  p: PanelContext,
  draw: (v: FirewallReport) => void,
): Promise<{ get: () => FirewallReport; set: (v: FirewallReport) => void; reload: (fresh?: boolean) => Promise<void>; stop: () => void }> {
  const { ctx, actions } = p;
  let view = await ctx.api.get<FirewallReport>("/api/security/firewall");
  let disposed = false;
  let loading = false;
  const checked = liveLabel();
  actions.replaceChildren(checked);
  const set = (next: FirewallReport): void => {
    view = next;
    checked.lastChild!.textContent = `Live · ${formatTime(next.checkedAt)}`;
    checked.title = `Updates by itself. Last look: ${formatDateTime(next.checkedAt)}`;
    draw(next);
  };
  async function reload(fresh = false): Promise<void> {
    if (loading || disposed) return;
    loading = true;
    try {
      const next = await ctx.api.get<FirewallReport>("/api/security/firewall", fresh ? { fresh: 1 } : undefined);
      if (!disposed) set(next);
    } catch {
      /* the page keeps its last look; the next one comes soon */
    } finally {
      loading = false;
    }
  }
  set(view);
  const realtime = getRealtime(ctx.events);
  const soon = debounceTask(() => void reload(), 300);
  const poll = window.setInterval(() => {
    if (document.visibilityState === "visible") void reload();
  }, POLL_MS);
  const stops = [
    realtime.on<{ part?: string }>("security.changed", (data) => {
      if (!data || data.part === "firewall") soon.run();
    }),
    realtime.onResync(() => soon.run()),
  ];
  return {
    get: () => view,
    set,
    reload,
    stop: () => {
      disposed = true;
      window.clearInterval(poll);
      soon.cancel();
      for (const stop of stops) stop();
    },
  };
}

export function helperBanner(v: FirewallReport): HTMLElement {
  return h(
    "div",
    { class: "sec-helper" },
    banner({
      kind: "info",
      title: "Firewall details come from the root helper",
      message: v.helperError ?? "Turn it on once in Terminal on the server:",
    }),
    codeValue("sudo rast terminal enable"),
  );
}

export function countTable(title: string, rows: Count[], empty: string, format: (value: string) => string = (value) => value): HTMLElement {
  return h(
    "div",
    { class: "sec-counts" },
    h("div", { class: "sec-counts-title small muted" }, title),
    rows.length
      ? h("ul", { class: "sec-count-list" }, ...rows.map((row) => h("li", {}, h("code", {}, format(row.value)), h("span", { class: "small muted" }, formatCount(row.count)))))
      : h("div", { class: "small faint" }, empty),
  );
}

function hourChart(blocked: Blocked): HTMLElement {
  const max = Math.max(1, ...blocked.hours.map((hour) => hour.count));
  const bars = blocked.hours.map((hour, index) => {
    const label = `${formatTime(hour.ts).slice(0, 5)} · ${plural(hour.count, "blocked packet")}`;
    const height = hour.count ? Math.max(4, Math.round((hour.count / max) * 100)) : 0;
    return h(
      "div",
      { class: "sec-bar", title: label, ariaLabel: label },
      h("span", { class: `sec-bar-fill${hour.count ? "" : " is-empty"}`, style: `height:${height}%` }),
      index % 6 === 0 ? h("span", { class: "sec-bar-tick" }, formatTime(hour.ts).slice(0, 5)) : null,
    );
  });
  return h("div", { class: "sec-chart", role: "img", ariaLabel: `${plural(blocked.total, "blocked packet")} in the last 24 hours` }, ...bars);
}

export function rawBlock(title: string, text: string): HTMLElement {
  return h("details", { class: "sec-raw" }, h("summary", {}, title), h("pre", {}, text));
}

const ACTION_LABEL: Record<string, string> = { allow: "Allow", deny: "Deny", reject: "Reject", limit: "Limit" };
const ACTION_TONE: Record<string, Tone> = { allow: "ok", deny: "error", reject: "error", limit: "info" };

function portsOf(rule: AddedRule): string {
  if (rule.app) return rule.app;
  if (!rule.port) return "All";
  return rule.port.replace(/:/g, "–").replace(/,/g, ", ");
}

function sourceOf(rule: AddedRule): string {
  return rule.from === "any" ? "All" : rule.from;
}

// ---------------------------------------------------------------------------
// Firewall
// ---------------------------------------------------------------------------

export async function renderFirewallPanel(p: PanelContext): Promise<() => void> {
  const { ctx, host } = p;
  let policy = await ctx.api.get<PolicyView>("/api/security/policy");
  let selected: string | null = null;

  // General: Enable firewall + notifications, with Reset / Apply.
  const enable = checkOption({ label: "Enable firewall" });
  const enableHint = h("p", { class: "syn-hint is-under" });
  enable.el.appendChild(enableHint);
  const notify = checkOption({
    label: "Enable firewall notifications",
    hint: "Notify administrators when the firewall or fail2ban stops, and when it runs again.",
  });
  const general = h("div", {});
  const rules = h("div", {});
  const blockedBox = h("div", {});
  const portsBox = h("div", {});
  let baseline = { enabled: false, notify: true };
  const readGeneral = () => ({ enabled: enable.input.checked, notify: notify.input.checked });
  const sameGeneral = (): boolean => JSON.stringify(readGeneral()) === JSON.stringify(baseline);
  const bar = applyBar({
    onReset: () => fillGeneral(report.get()),
    onApply: () => applyGeneral(),
  });
  const onGeneralChange = (): void => bar.setDirty(!sameGeneral());
  enable.input.addEventListener("change", onGeneralChange);
  notify.input.addEventListener("change", onGeneralChange);

  host.append(
    panelSection("General", [general]),
    panelSection("Firewall Rules", [rules]),
    panelSection("Blocked Connections", [blockedBox], { aside: h("span", { class: "small muted" }, "last 24 hours") }),
    panelSection("Open Ports", [portsBox]),
    h("div", { class: "syn-spacer" }),
    bar.el,
  );

  function fillGeneral(v: FirewallReport): void {
    enable.input.checked = Boolean(v.ufw?.active);
    notify.input.checked = policy.policy.firewallNotify;
    baseline = readGeneral();
    bar.setDirty(false);
  }

  async function applyGeneral(): Promise<void> {
    const v = report.get();
    const want = readGeneral();
    try {
      if (v.ufw && want.enabled !== baseline.enabled) {
        const ok = await confirmEnable(v, want.enabled);
        if (!ok) return;
        report.set(await ctx.api.post<FirewallReport>("/api/security/firewall/enable", { enabled: want.enabled }));
      }
      if (want.notify !== baseline.notify) {
        policy = await ctx.api.put<PolicyView>("/api/security/policy", { firewallNotify: want.notify });
      }
      fillGeneral(report.get());
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  async function confirmEnable(v: FirewallReport, on: boolean): Promise<boolean> {
    if (!on) {
      return confirmDialog({
        title: "Turn the firewall off",
        message: "Every listening port becomes reachable from other machines until the firewall is on again.",
        confirmLabel: "Turn off",
        danger: true,
        within: ctx.root,
      });
    }
    const allowed = new Set((v.ufw?.added ?? []).filter((r) => r.action !== "deny" && r.action !== "reject").map((r) => r.port ?? ""));
    const closing = v.ports.filter((port) => port.exposure === "open" && !port.process?.includes("docker") && !allowed.has(String(port.port)));
    const lines = closing.slice(0, 8).map((port) => `${port.port}/${port.proto}${port.process ? ` (${port.process})` : ""}`);
    return confirmDialog({
      title: "Turn the firewall on",
      message:
        `ufw turns away incoming connections without an Allow rule (default: ${v.ufw?.incoming ?? "deny"} incoming).` +
        (lines.length ? ` These ports have no Allow rule yet: ${lines.join(", ")}${closing.length > lines.length ? "…" : ""}.` : "") +
        " RAST keeps working through this page and Cloudflare Tunnel.",
      confirmLabel: "Turn on",
      within: ctx.root,
    });
  }

  function drawGeneral(v: FirewallReport): void {
    if (!v.helper) {
      general.replaceChildren(helperBanner(v));
      return;
    }
    const parts: Array<Node | null> = [];
    if (v.ufw) {
      enable.input.disabled = false;
      enableHint.textContent = v.ufw.active
        ? `On. Incoming connections without an Allow rule below are turned away (${v.ufw.incoming ?? "deny"} incoming, ${v.ufw.outgoing ?? "allow"} outgoing).`
        : "Off: every listening port is reachable from other machines.";
      parts.push(enable.el);
    } else {
      enable.input.disabled = true;
      const other = v.firewalld?.running
        ? `firewalld runs this server's firewall${v.firewalld.zone ? ` (zone ${v.firewalld.zone})` : ""}; the iptables tab shows its rules.`
        : v.active
          ? `${v.backend ?? "iptables"} rules filter incoming traffic; the iptables tab lists them.`
          : "ufw gives this page its firewall switch and rule list. Install adds it, turned off until you turn it on here.";
      parts.push(valueRow("Firewall", v.active ? `${v.backend ?? "Firewall"} · on` : "Off"), hint(other));
      if (!v.firewalld?.running && !v.active) {
        parts.push(
          installBox(p, jobs, {
            component: "ufw",
            label: "Install ufw",
            jobId: v.installing?.ufw ?? null,
            onStarted: () => void report.reload(),
          }),
        );
      }
    }
    parts.push(notify.el);
    if (v.ufw?.error) parts.push(hint(v.ufw.error));
    general.replaceChildren(...parts.filter((part): part is Node => part !== null));
    if (sameGeneral() || !bar.el.isConnected) fillGeneral(v);
  }

  function drawRules(v: FirewallReport): void {
    if (!v.helper) {
      rules.replaceChildren(hint("Shown once the root helper runs."));
      return;
    }
    if (!v.ufw) {
      rules.replaceChildren(hint(v.firewalld?.running || v.active ? "The iptables tab lists this firewall's rules." : "Once ufw is installed (General, above), its rules are listed and changed here."));
      return;
    }
    const added = v.ufw.added.filter((rule) => rule.direction === "in" && !rule.route);
    if (selected && !added.some((rule) => rule.spec === selected)) selected = null;
    const deleteButton = toolButton("Delete", () => void deleteRule(), { disabled: !selected });
    const rows = added.map((rule) => {
      const row = h(
        "tr",
        { class: `is-selectable${rule.spec === selected ? " is-selected" : ""}`, tabIndex: 0, ariaSelected: rule.spec === selected },
        h("td", {}, badge(ACTION_LABEL[rule.action] ?? rule.action, ACTION_TONE[rule.action] ?? "neutral")),
        h("td", { class: "sec-nowrap" }, rule.port || rule.app ? h("code", {}, portsOf(rule)) : h("span", {}, "All")),
        h("td", {}, rule.proto ? rule.proto.toUpperCase() : rule.app ? "Profile" : "All"),
        h("td", {}, rule.from === "any" ? h("span", {}, "All") : h("code", {}, sourceOf(rule))),
        h("td", {}, rule.interface ?? h("span", { class: "muted" }, "All")),
        h("td", { class: "small muted" }, rule.comment ?? ""),
      );
      const pick = (): void => {
        selected = selected === rule.spec ? null : rule.spec;
        drawRules(report.get());
      };
      row.addEventListener("click", pick);
      row.addEventListener("keydown", (event) => {
        if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          pick();
        } else if (event.key === "Delete" && selected === rule.spec) {
          void deleteRule();
        }
      });
      return row;
    });
    const outRules = v.ufw.added.length - added.length;
    rules.replaceChildren(
      ...[
      toolbar(
        toolButton("Create", () => createRuleDialog(), { primary: true }),
        deleteButton,
        h("span", { class: "syn-toolbar-end small muted" }, `Default: ${v.ufw.incoming ?? "deny"} incoming · ${v.ufw.outgoing ?? "allow"} outgoing`),
      ),
      added.length
        ? h(
            "div",
            { class: "syn-table-wrap" },
            h(
              "table",
              { class: "syn-table" },
              h("thead", {}, h("tr", {}, h("th", {}, "Action"), h("th", {}, "Ports"), h("th", {}, "Protocol"), h("th", {}, "Source IP"), h("th", {}, "Interface"), h("th", {}, "Description"))),
              h("tbody", {}, ...rows),
            ),
          )
        : emptyList("No rules yet: the default policy decides."),
      v.ufw.active ? null : hint("These rules take effect when the firewall is on."),
      outRules ? hint(`${plural(outRules, "outgoing or routed rule")} more; the iptables tab lists every rule.`) : null,
      hint("Each rule covers IPv4 and IPv6. Rules apply in this order; the first one that matches decides."),
      ].filter((node): node is HTMLElement => node !== null),
    );
  }

  async function deleteRule(): Promise<void> {
    const spec = selected;
    const rule = report.get().ufw?.added.find((r) => r.spec === spec);
    if (!spec || !rule) return;
    const ok = await confirmDialog({
      title: "Delete this rule",
      message: `${ACTION_LABEL[rule.action] ?? rule.action} ${portsOf(rule)}${rule.proto ? `/${rule.proto}` : ""} from ${sourceOf(rule)}${rule.interface ? ` on ${rule.interface}` : ""}${rule.comment ? ` (${rule.comment})` : ""}. ufw applies the change at once.`,
      confirmLabel: "Delete",
      danger: true,
      within: ctx.root,
    });
    if (!ok) return;
    try {
      report.set(await ctx.api.post<FirewallReport>("/api/security/firewall/rules/delete", { spec }));
      selected = null;
      drawRules(report.get());
      ctx.toast.success("Rule deleted.");
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  function createRuleDialog(): void {
    const action = h(
      "select",
      { class: "select" },
      h("option", { value: "allow" }, "Allow"),
      h("option", { value: "deny" }, "Deny"),
      h("option", { value: "reject" }, "Reject (tell the sender)"),
      h("option", { value: "limit" }, "Limit (allow, slow down repeated connections)"),
    ) as HTMLSelectElement;
    const ports = h("input", { class: "input", type: "text", placeholder: "All ports, or 22, 80,443, 8000:8100", autocomplete: "off" }) as HTMLInputElement;
    const proto = h(
      "select",
      { class: "select" },
      h("option", { value: "tcp" }, "TCP"),
      h("option", { value: "udp" }, "UDP"),
      h("option", { value: "any" }, "TCP and UDP"),
    ) as HTMLSelectElement;
    const source = h("input", { class: "input", type: "text", placeholder: "All, or 192.168.1.0/24, 203.0.113.7", autocomplete: "off" }) as HTMLInputElement;
    const iface = h("input", { class: "input", type: "text", placeholder: "All, or eth0, tailscale0", autocomplete: "off" }) as HTMLInputElement;
    const comment = h("input", { class: "input", type: "text", placeholder: "Optional, e.g. Web server", autocomplete: "off" }) as HTMLInputElement;
    comment.maxLength = 80;
    const error = h("p", { class: "small sec-warn", role: "alert" });
    const field = (label: string, control: HTMLElement, note?: string): HTMLElement =>
      h("label", { class: "syn-field" }, h("span", { class: "syn-field-label" }, label), h("span", { class: "syn-field-control" }, control), note ? h("span", { class: "small muted" }, note) : null);
    const body = h(
      "div",
      { class: "sec-dialog" },
      field("Action", action),
      field("Ports", ports),
      field("Protocol", proto),
      field("Source IP", source),
      field("Interface", iface),
      field("Description", comment),
      hint("Incoming connections that match are allowed or turned away. Leave a box empty for all."),
      error,
    );
    modal({
      title: "Create rule",
      body,
      within: ctx.root,
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Create",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            error.textContent = "";
            try {
              report.set(
                await ctx.api.post<FirewallReport>("/api/security/firewall/rules", {
                  action: action.value,
                  port: ports.value.trim(),
                  proto: ports.value.trim() ? proto.value : "any",
                  from: source.value.trim(),
                  interface: iface.value.trim(),
                  comment: comment.value.trim(),
                }),
              );
              close();
              ctx.toast.success("Rule created.");
            } catch (err) {
              error.textContent = apiErrorMessage(err);
            }
          },
        },
      ],
    });
    window.setTimeout(() => ports.focus(), 50);
  }

  function drawBlocked(v: FirewallReport): void {
    const b = v.blocked;
    if (!v.helper) {
      blockedBox.replaceChildren(hint("Shown once the root helper runs."));
      return;
    }
    if (!b) {
      blockedBox.replaceChildren(hint("The kernel log is not available here, so blocked connections are not counted."));
      return;
    }
    blockedBox.replaceChildren(
      h(
        "div",
        { class: "sec-big" },
        h("strong", {}, formatCount(b.total)),
        h("span", { class: "muted" }, b.total === 1 ? " packet turned away" : " packets turned away"),
        b.recent.length ? h("button", { class: "btn btn-sm sec-big-action", type: "button", onClick: () => recentDialog() }, "Recent") : null,
      ),
      hourChart(b),
      h(
        "div",
        { class: "sec-count-grid" },
        countTable("Top sources", b.sources, "Nobody yet"),
        countTable("Top ports", b.ports, "Nothing yet", (value) => value.replace("/", " / ")),
      ),
      hint(v.ufw ? "Counted from the kernel log. ufw logs a few packets a minute per rule, so busy hours show a sample." : "Counted from the kernel log entries the firewall writes for refused packets."),
    );
  }

  /** Open dialogs that redraw with each new report. */
  const liveDialogs = new Set<(v: FirewallReport) => void>();

  function recentDialog(): void {
    const body = h("div", { class: "syn-table-wrap" });
    const draw = (v: FirewallReport): void => {
      const b = v.blocked;
      body.replaceChildren(
        b?.recent.length
          ? h(
              "table",
              { class: "syn-table" },
              h("thead", {}, h("tr", {}, h("th", {}, "When"), h("th", {}, "From"), h("th", {}, "To port"), h("th", {}, "Interface"), h("th", {}, "Rule"))),
              h(
                "tbody",
                {},
                ...b.recent.map((packet) =>
              h(
                "tr",
                {},
                h("td", { class: "small", title: formatDateTime(packet.ts) }, relativeTime(packet.ts)),
                h("td", {}, h("code", {}, packet.src ?? "?")),
                h("td", {}, packet.port ? `${packet.port}${packet.proto ? ` / ${packet.proto}` : ""}` : packet.proto ?? "—"),
                h("td", { class: "small muted" }, packet.iface ?? "—"),
                  h("td", { class: "small muted" }, packet.label || "—"),
                  ),
                ),
              ),
            )
          : emptyList("Nothing turned away lately."),
      );
    };
    draw(report.get());
    liveDialogs.add(draw);
    modal({
      title: "Recently turned away",
      wide: true,
      within: ctx.root,
      body,
      onClose: () => liveDialogs.delete(draw),
      actions: [{ label: "Done", variant: "primary", onClick: (close) => close() }],
    });
  }

  function drawPorts(v: FirewallReport): void {
    if (!v.helper) {
      portsBox.replaceChildren(hint("Shown once the root helper runs."));
      return;
    }
    const tone: Record<string, Tone> = { open: "warn", limited: "info", blocked: "ok" };
    const label: Record<string, string> = { open: "Open", limited: "Limited", blocked: "Blocked" };
    const showAddress = (address: string): string => (address === "0.0.0.0" || address === "::" || address === "*" ? "All addresses" : address);
    portsBox.replaceChildren(
      v.ports.length
        ? h(
            "div",
            { class: "syn-table-wrap" },
            h(
              "table",
              { class: "syn-table" },
              h("thead", {}, h("tr", {}, h("th", {}, "Port"), h("th", {}, "Program"), h("th", {}, "Listens on"), h("th", {}, "Reachable"))),
              h(
                "tbody",
                {},
                ...v.ports.map((port) =>
                  h(
                    "tr",
                    {},
                    h("td", { class: "sec-nowrap" }, h("code", {}, `${port.port}`), h("span", { class: "small muted" }, ` ${port.proto}`)),
                    h("td", {}, port.process ?? "—"),
                    h("td", { class: "small" }, [...new Set(port.addresses.map(showAddress))].join(", ")),
                    h(
                      "td",
                      {},
                      port.exposure ? badge(label[port.exposure] ?? port.exposure, tone[port.exposure] ?? "neutral") : h("span", { class: "small muted" }, "—"),
                      port.exposureDetail ? h("div", { class: "small muted" }, port.exposureDetail) : null,
                    ),
                  ),
                ),
              ),
            ),
          )
        : emptyList("Nothing listens beyond this machine."),
      hint(`${plural(v.localPorts, "more service")} listen on this machine only (localhost). "Reachable" reads ufw's rules as a guide; rule order and Docker can change the picture.`),
    );
  }

  const jobs = jobTracker(p, () => void report.reload(true));
  const report = await liveReport(p, (v) => {
    drawGeneral(v);
    drawRules(v);
    drawBlocked(v);
    drawPorts(v);
    for (const draw of liveDialogs) draw(v);
  });
  fillGeneral(report.get());
  const realtime = getRealtime(ctx.events);
  const stopPolicy = realtime.on<{ part?: string }>("security.changed", (data) => {
    if (data?.part !== "policy") return;
    void ctx.api.get<PolicyView>("/api/security/policy").then((next) => {
      policy = next;
      if (sameGeneral()) fillGeneral(report.get());
    }, () => undefined);
  });
  return () => {
    report.stop();
    jobs.stop();
    stopPolicy();
    liveDialogs.clear();
  };
}

// ---------------------------------------------------------------------------
// Protection
// ---------------------------------------------------------------------------

export async function renderProtectionPanel(p: PanelContext): Promise<() => void> {
  const { ctx, host } = p;
  let policy = await ctx.api.get<PolicyView>("/api/security/policy");
  let lists = await ctx.api.get<BlockLists>("/api/security/autoblock");

  const auto = checkOption({
    label: "Enable auto block",
    hint: "Turn away an address from RAST after it fails to sign in too often. This machine and the allow list are never blocked.",
  });
  const attempts = numberField({ label: "Failed sign-ins", value: policy.policy.blockAttempts, min: 3, max: 100 });
  const within = numberField({ label: "Within", value: policy.policy.blockWindowMinutes, min: 1, max: 1440, unit: "minutes" });
  const expire = checkOption({ label: "Enable block expiration" });
  const days = numberField({ label: "Unblock after", value: policy.policy.blockDays || 1, min: 1, max: 365, unit: "days" });
  const listsButton = toolButton("Allow/Block List", () => listsDialog());
  const proxyNote = h("div", {});
  const blockedNow = h("span", { class: "small muted" });

  let baseline = "";
  const read = () => ({
    autoBlock: auto.input.checked,
    blockAttempts: attempts.value(),
    blockWindowMinutes: within.value(),
    blockDays: expire.input.checked ? days.value() : 0,
  });
  const sync = (): void => {
    const on = auto.input.checked;
    attempts.setDisabled(!on);
    within.setDisabled(!on);
    expire.input.disabled = !on;
    expire.el.classList.toggle("is-disabled", !on);
    days.setDisabled(!on || !expire.input.checked);
  };
  const fill = (view: PolicyView): void => {
    policy = view;
    auto.input.checked = view.policy.autoBlock;
    attempts.input.value = String(view.policy.blockAttempts);
    within.input.value = String(view.policy.blockWindowMinutes);
    expire.input.checked = view.policy.blockDays > 0;
    if (view.policy.blockDays > 0) days.input.value = String(view.policy.blockDays);
    sync();
    baseline = JSON.stringify(read());
    bar.setDirty(false);
    proxyNote.replaceChildren(
      ...(view.trustedProxies.length || !view.publicUrl
        ? []
        : [banner({ kind: "warn", title: "Visitors' addresses are not known", message: "RAST has no trusted proxy, so behind a proxy every visitor looks like 127.0.0.1, which is never blocked. List the proxy in trusted_proxies in the server configuration." })]),
    );
  };
  const bar = applyBar({
    onReset: () => fill(policy),
    onApply: async () => {
      try {
        fill(await ctx.api.put<PolicyView>("/api/security/policy", read()));
      } catch (error) {
        ctx.toast.error(apiErrorMessage(error));
      }
    },
  });
  const changed = (): void => {
    sync();
    bar.setDirty(JSON.stringify(read()) !== baseline);
  };

  const autoSection = panelSection("Auto Block", [
    auto.el,
    h("div", { class: "syn-indent" }, attempts.el, within.el, expire.el, h("div", { class: "syn-indent" }, days.el)),
    proxyNote,
    toolbar(listsButton, blockedNow),
  ]);
  autoSection.addEventListener("input", changed);
  autoSection.addEventListener("change", changed);
  host.append(
    autoSection,
    hint("Auto Block guards RAST's own sign-in page. SSH and other services: the fail2ban tab."),
    h("div", { class: "syn-spacer" }),
    bar.el,
  );
  fill(policy);

  const drawCount = (): void => {
    blockedNow.textContent = lists.blocked.length ? `${plural(lists.blocked.length, "address", "addresses")} blocked now` : "Nothing blocked now";
  };
  drawCount();

  // ---- Allow / block lists dialog -------------------------------------------------
  const liveLists = new Set<() => void>();
  function listsDialog(): void {
    let which: "block" | "allow" = "block";
    let picked: string | null = null;
    const body = h("div", { class: "sec-dialog" });
    const draw = (): void => {
      const entries = which === "block" ? lists.blocked : lists.allow;
      if (picked && !entries.some((e) => e.value === picked)) picked = null;
      const switcher = h(
        "div",
        { class: "syn-tabs is-small" },
        ...(["block", "allow"] as const).map((id) =>
          h(
            "button",
            {
              class: `syn-tab${which === id ? " is-active" : ""}`,
              type: "button",
              onClick: () => {
                which = id;
                picked = null;
                draw();
              },
            },
            id === "block" ? `Block List (${formatCount(lists.blocked.length)})` : `Allow List (${formatCount(lists.allow.length)})`,
          ),
        ),
      );
      const remove = toolButton(which === "block" ? "Unblock" : "Delete", () => void removeEntry(which, picked), { disabled: !picked });
      body.replaceChildren(
        switcher,
        toolbar(toolButton("Create", () => addEntryDialog(which), { primary: true }), remove),
        entries.length
          ? h(
              "div",
              { class: "syn-table-wrap" },
              h(
                "table",
                { class: "syn-table" },
                h("thead", {}, h("tr", {}, h("th", {}, "IP address"), h("th", {}, which === "block" ? "Blocked" : "Added"), which === "block" ? h("th", {}, "Until") : null, h("th", {}, "Note"))),
                h(
                  "tbody",
                  {},
                  ...entries.map((entry) => {
                    const row = h(
                      "tr",
                      { class: `is-selectable${entry.value === picked ? " is-selected" : ""}` },
                      h("td", {}, h("code", {}, entry.value)),
                      h("td", { class: "small", title: formatDateTime(entry.addedAt) }, relativeTime(entry.addedAt)),
                      which === "block" ? h("td", { class: "small" }, entry.expiresAt ? formatDateTime(entry.expiresAt) : "Until unblocked") : null,
                      h("td", { class: "small muted" }, [entry.source === "auto" ? "Auto block" : entry.addedBy ? `By ${entry.addedBy}` : "", entry.note].filter(Boolean).join(" · ")),
                    );
                    row.addEventListener("click", () => {
                      picked = picked === entry.value ? null : entry.value;
                      draw();
                    });
                    return row;
                  }),
                ),
              ),
            )
          : emptyList(which === "block" ? "No address is blocked." : "The allow list is empty."),
        hint(which === "block" ? "Blocked addresses get an error page from RAST. Auto block adds addresses here by itself." : "Addresses and networks here are never blocked, for example your office network."),
      );
    };
    liveLists.add(draw);
    draw();
    modal({
      title: "Allow/Block List",
      body,
      wide: true,
      within: ctx.root,
      onClose: () => liveLists.delete(draw),
      actions: [{ label: "Done", variant: "primary", onClick: (close) => close() }],
    });
  }

  function redrawLists(): void {
    drawCount();
    for (const draw of liveLists) draw();
  }

  async function removeEntry(list: "block" | "allow", value: string | null): Promise<void> {
    if (!value) return;
    const ok = await confirmDialog({
      title: list === "block" ? `Unblock ${value}` : `Delete ${value}`,
      message: list === "block" ? `${value} may open RAST again. Auto block blocks it again if it keeps failing to sign in.` : `${value} can be blocked again by auto block.`,
      confirmLabel: list === "block" ? "Unblock" : "Delete",
      within: ctx.root,
    });
    if (!ok) return;
    try {
      lists = await ctx.api.post<BlockLists>("/api/security/autoblock/remove", { list, value });
      redrawLists();
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  function addEntryDialog(list: "block" | "allow"): void {
    const value = h("input", { class: "input", type: "text", placeholder: "203.0.113.7 or 198.51.100.0/24", autocomplete: "off" }) as HTMLInputElement;
    const note = h("input", { class: "input", type: "text", placeholder: "Optional", autocomplete: "off" }) as HTMLInputElement;
    note.maxLength = 120;
    const keep = h("input", { class: "input syn-number", type: "number", min: "0", max: "365", step: "1", value: "0" }) as HTMLInputElement;
    const error = h("p", { class: "small sec-warn", role: "alert" });
    const field = (label: string, control: HTMLElement, unit?: string): HTMLElement =>
      h("label", { class: "syn-field" }, h("span", { class: "syn-field-label" }, label), h("span", { class: "syn-field-control" }, control, unit ? h("span", { class: "syn-unit muted" }, unit) : null));
    modal({
      title: list === "block" ? "Block an address" : "Allow an address",
      within: ctx.root,
      body: h(
        "div",
        { class: "sec-dialog" },
        field("IP address or network", value),
        list === "block" ? field("Block for", keep, "days (0 = until unblocked)") : null,
        field("Note", note),
        error,
      ),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: list === "block" ? "Block" : "Allow",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            error.textContent = "";
            try {
              lists = await ctx.api.post<BlockLists>("/api/security/autoblock", {
                list,
                value: value.value.trim(),
                note: note.value.trim(),
                days: Math.round(Number(keep.value) || 0),
              });
              redrawLists();
              close();
            } catch (err) {
              error.textContent = apiErrorMessage(err);
            }
          },
        },
      ],
    });
    window.setTimeout(() => value.focus(), 50);
  }

  const realtime = getRealtime(ctx.events);
  const reloadLists = debounceTask(() => {
    void ctx.api.get<BlockLists>("/api/security/autoblock").then((next) => {
      lists = next;
      redrawLists();
    }, () => undefined);
  }, 250);
  const reloadPolicy = debounceTask(() => {
    void ctx.api.get<PolicyView>("/api/security/policy").then((next) => {
      if (JSON.stringify(read()) === baseline) fill(next);
      else policy = next;
    }, () => undefined);
  }, 250);
  const stops = [
    realtime.on<{ part?: string }>("security.changed", (data) => {
      if (data?.part === "protection") reloadLists.run();
      if (data?.part === "policy") reloadPolicy.run();
    }),
    realtime.onResync(() => {
      reloadLists.run();
      reloadPolicy.run();
    }),
  ];
  return () => {
    reloadLists.cancel();
    reloadPolicy.cancel();
    for (const stop of stops) stop();
    liveLists.clear();
  };
}

