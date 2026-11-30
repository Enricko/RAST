// Control Panel → Security: the firewall, fail2ban, blocked connections,
// failed SSH sign-ins and the ports open to other machines. Everything comes
// from the root helper (GET /api/security/firewall); the page asks again every
// 30 seconds while it is open and at once when `security.changed` says the
// firewall changed. Tiles show one line each; details open in dialogs that
// follow the live data.

import "./security.css";
import { apiErrorMessage } from "../../core/api";
import { badge, banner, codeValue, kvList, type Tone } from "../../core/components";
import { h } from "../../core/dom";
import { formatCount, formatDateTime, formatTime, relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { debounceTask, getRealtime } from "../../core/realtime";
import { confirmDialog, modal } from "../../core/ui";
import { pageIntro, type TabRenderContext } from "./common";

/** How often an open page asks again. */
const POLL_MS = 30_000;

interface Count {
  value: string;
  count: number;
}

interface UfwRule {
  to: string;
  action: string;
  from: string;
  comment: string | null;
  v6: boolean;
}

interface Ufw {
  active: boolean;
  logging: string | null;
  incoming: string | null;
  outgoing: string | null;
  routed: string | null;
  rules: UfwRule[];
  error?: string;
}

interface Iptables {
  policies: Record<string, string>;
  rules: number;
  chains: number;
  raw: string;
}

interface Jail {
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

interface FirewallReport {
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
  fail2ban: { installed: boolean; running: boolean; jails: Jail[] };
  blocked: Blocked | null;
  ssh: { total: number; sources: Count[] } | null;
  ports: Listener[];
  localPorts: number;
  truncated: boolean;
}

type TileState = "ok" | "warn" | "off";

const BACKEND_NAMES: Record<string, string> = {
  ufw: "ufw",
  firewalld: "firewalld",
  iptables: "iptables",
  nftables: "nftables",
};

export async function renderSecurityTab(tab: TabRenderContext): Promise<(() => void) | void> {
  const { ctx, host, actions } = tab;
  host.replaceChildren();
  actions.replaceChildren();
  let view: FirewallReport | null = null;
  let disposed = false;
  let loading = false;
  // Parts of open dialogs that follow the live data.
  const live = new Map<HTMLElement, (v: FirewallReport) => void>();
  const keepLive = (el: HTMLElement, draw: (v: FirewallReport) => void): void => {
    live.set(el, draw);
    if (view) draw(view);
  };

  const checked = h("span", { class: "small muted" });
  const refreshButton = h(
    "button",
    { class: "btn btn-sm", type: "button", onClick: () => void load({ fresh: true }) },
    iconSvg("refresh", 14),
    "Refresh",
  ) as HTMLButtonElement;
  actions.append(checked, refreshButton);
  const content = h("div", { class: "sec-page" }, h("div", { class: "loading-block" }, h("span", { class: "spinner" }), h("span", { class: "muted" }, "Asking the firewall…")));
  host.append(pageIntro(null, "The firewall, fail2ban and the connections the server turned away. This page follows changes as they happen."), content);

  async function load(options: { fresh?: boolean; quiet?: boolean } = {}): Promise<void> {
    if (loading || disposed) return;
    loading = true;
    refreshButton.disabled = true;
    try {
      view = await ctx.api.get<FirewallReport>("/api/security/firewall", options.fresh ? { fresh: 1 } : undefined);
      if (!disposed) render();
    } catch (error) {
      if (disposed) return;
      if (options.quiet && view) return;
      content.replaceChildren(
        h(
          "div",
          { class: "error-state" },
          h("div", { class: "error-title" }, "Could not load Security"),
          h("div", { class: "error-detail" }, apiErrorMessage(error)),
          h("button", { class: "btn btn-sm", type: "button", onClick: () => void load() }, "Retry"),
        ),
      );
    } finally {
      loading = false;
      refreshButton.disabled = false;
    }
  }

  // ---- Pieces ---------------------------------------------------------------

  const note = (text: string, tone: "muted" | "warn" = "muted"): HTMLElement => h("p", { class: `small ${tone === "warn" ? "sec-warn" : "muted"}` }, text);
  const plural = (n: number, one: string, many = `${one}s`): string => `${formatCount(n)} ${n === 1 ? one : many}`;

  function tile(icon: string, label: string, value: string, state: TileState, action: string, onClick: () => void): HTMLElement {
    return h(
      "section",
      { class: `sec-tile is-${state}` },
      h("span", { class: "sec-tile-icon" }, iconSvg(icon, 20)),
      h("span", { class: "sec-tile-label small muted" }, label),
      h("strong", { class: "sec-tile-value", title: value }, value),
      h("button", { class: "btn btn-sm", type: "button", onClick }, action),
    );
  }

  function firewallLine(v: FirewallReport): [string, TileState] {
    if (!v.helper) return ["Needs the root helper", "off"];
    const name = v.backend ? BACKEND_NAMES[v.backend] ?? v.backend : "Firewall";
    if (!v.active) return [v.backend ? `${name} is off` : "No firewall", "warn"];
    return [`${name} · on`, "ok"];
  }

  function fail2banLine(v: FirewallReport): [string, TileState] {
    const f = v.fail2ban;
    if (!v.helper) return ["Needs the root helper", "off"];
    if (!f.installed) return ["Not installed", "off"];
    if (!f.running) return ["Stopped", "warn"];
    const banned = f.jails.reduce((sum, jail) => sum + jail.currentlyBanned, 0);
    return [`${plural(f.jails.length, "jail")} · ${formatCount(banned)} banned`, "ok"];
  }

  function portsLine(v: FirewallReport): [string, TileState] {
    if (!v.helper) return ["Needs the root helper", "off"];
    const open = v.ports.filter((p) => p.exposure === "open").length;
    const limited = v.ports.filter((p) => p.exposure === "limited").length;
    if (!v.ports.length) return ["Nothing listens outside", "ok"];
    if (v.ports.every((p) => p.exposure === null)) return [plural(v.ports.length, "port"), "ok"];
    const parts = [`${formatCount(open)} open`];
    if (limited) parts.push(`${formatCount(limited)} limited`);
    return [parts.join(" · "), open > 0 && !v.active ? "warn" : "ok"];
  }

  // ---- Blocked chart ------------------------------------------------------------

  function hourChart(blocked: Blocked, tall = false): HTMLElement {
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
    return h("div", { class: `sec-chart${tall ? " is-tall" : ""}`, role: "img", ariaLabel: `${plural(blocked.total, "blocked packet")} in the last 24 hours` }, ...bars);
  }

  function countTable(title: string, rows: Count[], empty: string, format: (value: string) => string = (value) => value): HTMLElement {
    return h(
      "div",
      { class: "sec-counts" },
      h("div", { class: "sec-counts-title small muted" }, title),
      rows.length
        ? h(
            "ul",
            { class: "sec-count-list" },
            ...rows.map((row) => h("li", {}, h("code", {}, format(row.value)), h("span", { class: "small muted" }, formatCount(row.count)))),
          )
        : h("div", { class: "small faint" }, empty),
    );
  }

  // ---- Dialogs ----------------------------------------------------------------

  function firewallDialog(): void {
    const box = h("div", { class: "sec-dialog" });
    keepLive(box, (v) => {
      const parts: Array<HTMLElement | null> = [];
      if (!v.helper) {
        parts.push(helperBanner(v));
        box.replaceChildren(...parts.filter((p): p is HTMLElement => p !== null));
        return;
      }
      const [line] = firewallLine(v);
      const ufw = v.ufw;
      const rows: Array<[string, string | Node | null]> = [["Firewall", v.active && ufw?.incoming ? `${line} · ${ufw.incoming} incoming` : line]];
      if (ufw) {
        rows.push(["Incoming", ufw.incoming], ["Outgoing", ufw.outgoing], ["Routed", ufw.routed], ["Logging", ufw.logging]);
      }
      if (v.firewalld) rows.push(["firewalld", v.firewalld.running ? `running${v.firewalld.zone ? ` · zone ${v.firewalld.zone}` : ""}` : "not running"]);
      if (v.iptables) rows.push(["iptables (IPv4)", policyLine(v.iptables)]);
      if (v.ip6tables) rows.push(["iptables (IPv6)", policyLine(v.ip6tables)]);
      parts.push(kvList(rows));
      if (ufw?.error) parts.push(note(ufw.error, "warn"));
      if (ufw) {
        parts.push(
          ufw.rules.length
            ? h(
                "div",
                { class: "cp-table-wrap" },
                h(
                  "table",
                  { class: "table sec-table" },
                  h("thead", {}, h("tr", {}, h("th", {}, "To"), h("th", {}, "Action"), h("th", {}, "From"), h("th", {}, "Note"))),
                  h(
                    "tbody",
                    {},
                    ...ufw.rules.map((rule) =>
                      h(
                        "tr",
                        {},
                        h("td", {}, h("code", {}, rule.to.replace(" (v6)", "")), rule.v6 ? badge("IPv6", "neutral") : null),
                        h("td", {}, badge(rule.action, rule.action.startsWith("ALLOW") ? "ok" : rule.action.startsWith("LIMIT") ? "info" : "error")),
                        h("td", {}, h("code", {}, rule.from.replace(" (v6)", ""))),
                        h("td", { class: "small muted" }, rule.comment ?? ""),
                      ),
                    ),
                  ),
                ),
              )
            : note("ufw has no rules of its own: its default policies decide."),
        );
        parts.push(h("div", { class: "sec-hint small muted" }, "Change rules in Terminal, for example ", h("code", {}, "sudo ufw allow 443/tcp"), ". This page shows the change by itself."));
      }
      if (v.firewalld?.detail) parts.push(rawBlock("firewalld zone", v.firewalld.detail, true));
      if (v.iptables?.raw) parts.push(rawBlock(`iptables rules, IPv4 (${formatCount(v.iptables.rules)})`, v.iptables.raw));
      if (v.ip6tables?.raw) parts.push(rawBlock(`iptables rules, IPv6 (${formatCount(v.ip6tables.rules)})`, v.ip6tables.raw));
      if (v.nftables) parts.push(rawBlock("nftables ruleset", v.nftables));
      box.replaceChildren(...parts.filter((p): p is HTMLElement => p !== null));
    });
    openDialog("Firewall", box, box);
  }

  function policyLine(ipt: Iptables): string {
    const policy = ["INPUT", "FORWARD", "OUTPUT"].map((chain) => `${chain} ${ipt.policies[chain] ?? "?"}`).join(" · ");
    return `${policy} · ${plural(ipt.rules, "rule")}`;
  }

  function rawBlock(title: string, text: string, open = false): HTMLElement {
    const details = h("details", { class: "sec-raw" }, h("summary", {}, title), h("pre", {}, text)) as HTMLDetailsElement;
    details.open = open;
    return details;
  }

  function blockedDialog(): void {
    const box = h("div", { class: "sec-dialog" });
    keepLive(box, (v) => {
      const b = v.blocked;
      if (!v.helper) {
        box.replaceChildren(helperBanner(v));
        return;
      }
      if (!b) {
        box.replaceChildren(note("The kernel log is not available here, so blocked connections are not counted."));
        return;
      }
      box.replaceChildren(
        h("div", { class: "sec-big" }, h("strong", {}, formatCount(b.total)), h("span", { class: "muted" }, " blocked in the last 24 hours")),
        hourChart(b, true),
        h(
          "div",
          { class: "sec-count-grid" },
          countTable("Top sources", b.sources, "Nobody yet"),
          countTable("Top ports", b.ports, "Nothing yet", (value) => value.replace("/", " / ")),
        ),
        ...(b.recent.length
          ? [h(
              "div",
              { class: "cp-table-wrap" },
              h(
                "table",
                { class: "table sec-table" },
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
              ),
            )]
          : []),
        note(v.ufw ? "Counted from the kernel log. ufw logs a few packets a minute per rule, so busy hours show a sample." : "Counted from the kernel log entries the firewall writes for refused packets."),
      );
    });
    openDialog("Blocked connections", box, box);
  }

  function fail2banDialog(): void {
    const box = h("div", { class: "sec-dialog" });
    keepLive(box, (v) => {
      const f = v.fail2ban;
      if (!v.helper) {
        box.replaceChildren(helperBanner(v));
        return;
      }
      if (!f.installed) {
        box.replaceChildren(
          h("p", {}, "fail2ban watches sign-in logs and bans addresses that keep failing (SSH and more). Install it in Terminal; its sshd jail works right away:"),
          codeValue("sudo apt install fail2ban"),
          note("This page lists its jails and banned addresses as soon as it runs."),
        );
        return;
      }
      if (!f.running) {
        box.replaceChildren(
          banner({ kind: "warn", title: "fail2ban is stopped", message: "Addresses that keep failing to sign in are not banned while it is stopped. Start it in Terminal:" }),
          codeValue("sudo systemctl enable --now fail2ban"),
        );
        return;
      }
      if (!f.jails.length) {
        box.replaceChildren(note("fail2ban runs without jails. Turn one on in /etc/fail2ban/jail.local, for example [sshd] with enabled = true."));
        return;
      }
      box.replaceChildren(...f.jails.map((jail) => jailCard(jail)));
    });
    openDialog("fail2ban", box, box);
  }

  function duration(seconds: number | null): string {
    if (seconds === null) return "?";
    if (seconds < 0) return "for good";
    if (seconds % 86400 === 0) return plural(seconds / 86400, "day");
    if (seconds % 3600 === 0) return plural(seconds / 3600, "hour");
    if (seconds % 60 === 0) return plural(seconds / 60, "minute");
    return plural(seconds, "second");
  }

  function jailCard(jail: Jail): HTMLElement {
    const rule =
      jail.maxretry !== null
        ? `Bans ${jail.bantime !== null && jail.bantime < 0 ? "for good" : `for ${duration(jail.bantime)}`} after ${plural(jail.maxretry, "failure")} within ${duration(jail.findtime)}.`
        : "";
    const ips = jail.banned.map((ip) =>
      h(
        "li",
        { class: "sec-ban" },
        h("code", {}, ip),
        h("button", { class: "btn btn-sm btn-ghost", type: "button", onClick: () => void unban(jail.name, ip) }, "Unban"),
      ),
    );
    return h(
      "section",
      { class: "sec-jail" },
      h(
        "div",
        { class: "sec-jail-head" },
        h("strong", {}, jail.name),
        badge(`${formatCount(jail.currentlyBanned)} banned`, jail.currentlyBanned ? "warn" : "ok"),
      ),
      h("div", { class: "small muted" }, `${formatCount(jail.totalBanned)} banned in total · ${formatCount(jail.currentlyFailed)} failing now · ${formatCount(jail.totalFailed)} failures in total`),
      rule ? h("div", { class: "small muted" }, rule) : null,
      ips.length ? h("ul", { class: "sec-ban-list" }, ...ips) : null,
      jail.bannedMore ? note(`${plural(jail.bannedMore, "more address", "more addresses")} banned; Terminal lists them all: sudo fail2ban-client status ${jail.name}`) : null,
    );
  }

  async function unban(jail: string, ip: string): Promise<void> {
    const ok = await confirmDialog({
      title: `Unban ${ip}`,
      message: `${ip} may connect again. fail2ban bans it again if it keeps failing to sign in (jail ${jail}).`,
      confirmLabel: "Unban",
      within: ctx.root,
    });
    if (!ok) return;
    try {
      view = await ctx.api.post<FirewallReport>("/api/security/fail2ban/unban", { jail, ip });
      render();
      ctx.toast.success(`${ip} is unbanned.`);
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  function portsDialog(): void {
    const box = h("div", { class: "sec-dialog" });
    keepLive(box, (v) => {
      if (!v.helper) {
        box.replaceChildren(helperBanner(v));
        return;
      }
      const tone: Record<string, Tone> = { open: "warn", limited: "info", blocked: "ok" };
      const label: Record<string, string> = { open: "Open", limited: "Limited", blocked: "Blocked" };
      const showAddress = (address: string): string => (address === "0.0.0.0" || address === "::" || address === "*" ? "all addresses" : address);
      box.replaceChildren(
        v.ports.length
          ? h(
              "div",
              { class: "cp-table-wrap" },
              h(
                "table",
                { class: "table sec-table" },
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
          : note("Nothing listens beyond this machine."),
        note(`${plural(v.localPorts, "more service")} listen on this machine only (localhost). "Reachable" reads ufw's rules as a guide; rule order and Docker can change the picture.`),
      );
    });
    openDialog("Open ports", box, box);
  }

  function sshDialog(): void {
    const box = h("div", { class: "sec-dialog" });
    keepLive(box, (v) => {
      if (!v.helper) {
        box.replaceChildren(helperBanner(v));
        return;
      }
      const ssh = v.ssh;
      if (!ssh) {
        box.replaceChildren(note("The system journal is not available here, so SSH sign-ins are not counted."));
        return;
      }
      box.replaceChildren(
        h("div", { class: "sec-big" }, h("strong", {}, formatCount(ssh.total)), h("span", { class: "muted" }, " failed SSH sign-ins in the last 24 hours")),
        countTable("Top sources", ssh.sources, "Nobody tried"),
        note(
          v.fail2ban.installed && v.fail2ban.running
            ? "fail2ban bans addresses that keep failing."
            : "fail2ban can ban addresses that keep failing: see the fail2ban tile.",
        ),
      );
    });
    openDialog("SSH sign-ins", box, box);
  }

  function openDialog(title: string, body: HTMLElement, liveEl: HTMLElement): void {
    modal({
      title,
      body,
      wide: true,
      within: ctx.root,
      onClose: () => live.delete(liveEl),
      actions: [
        { label: "Refresh", variant: "ghost", keepOpen: true, onClick: () => void load({ fresh: true }) },
        { label: "Done", variant: "primary", onClick: (close) => close() },
      ],
    });
  }

  function helperBanner(v: FirewallReport): HTMLElement {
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

  // ---- Page ---------------------------------------------------------------------

  function render(): void {
    if (!view) return;
    const v = view;
    checked.textContent = `Checked ${formatTime(v.checkedAt)}`;
    checked.title = formatDateTime(v.checkedAt);
    const [firewall, firewallState] = firewallLine(v);
    const [f2b, f2bState] = fail2banLine(v);
    const [ports, portsState] = portsLine(v);
    const blocked = v.blocked;
    const ssh = v.ssh;
    const tiles = h(
      "div",
      { class: "sec-tiles" },
      tile("shield", "Firewall", firewall, firewallState, "Rules", firewallDialog),
      tile("activity", "Blocked today", v.helper ? (blocked ? plural(blocked.total, "packet") : "Not counted") : "Needs the root helper", v.helper && blocked ? "ok" : "off", "Details", blockedDialog),
      tile("lock", "fail2ban", f2b, f2bState, v.fail2ban.installed ? "Jails" : "Set up", fail2banDialog),
      tile("network", "Open ports", ports, portsState, "Ports", portsDialog),
      tile("terminal", "SSH sign-ins", v.helper ? (ssh ? `${formatCount(ssh.total)} failed today` : "Not counted") : "Needs the root helper", v.helper && ssh ? (ssh.total > 0 && !(v.fail2ban.running) ? "warn" : "ok") : "off", "Details", sshDialog),
    );
    const blocks: HTMLElement[] = [];
    if (!v.helper) blocks.push(helperBanner(v));
    else if (!v.active) {
      blocks.push(
        banner({
          kind: "warn",
          title: "No firewall is filtering incoming traffic",
          message: h("div", {}, "Every port in Open ports is reachable from other machines. ufw turns on with: ", h("code", {}, "sudo ufw allow OpenSSH && sudo ufw enable")),
        }),
      );
    }
    blocks.push(tiles);
    if (v.helper && blocked) {
      blocks.push(
        h(
          "section",
          { class: "card sec-chart-card" },
          h(
            "div",
            { class: "card-head" },
            h("div", { class: "card-heading" }, h("h3", { class: "card-title" }, "Blocked connections · last 24 hours"), h("div", { class: "card-subtitle" }, blocked.sources[0] ? `Most from ${blocked.sources[0].value} (${formatCount(blocked.sources[0].count)})` : "Quiet so far")),
          ),
          h("div", { class: "card-body" }, hourChart(blocked)),
        ),
      );
    }
    if (v.truncated) blocks.push(note("The answer was long, so the last lists are shortened.", "muted"));
    content.replaceChildren(...blocks);
    for (const [el, draw] of live) {
      if (el.isConnected) draw(v);
      else live.delete(el);
    }
  }

  await load();
  const realtime = getRealtime(ctx.events);
  const refresh = debounceTask(() => void load({ quiet: true }), 300);
  const poll = window.setInterval(() => {
    if (document.visibilityState === "visible") void load({ quiet: true });
  }, POLL_MS);
  const stops = [
    realtime.on<{ part?: string }>("security.changed", (data) => {
      if (!data || data.part === "firewall") refresh.run();
    }),
    realtime.onResync(() => refresh.run()),
  ];
  return () => {
    disposed = true;
    window.clearInterval(poll);
    refresh.cancel();
    for (const stop of stops) stop();
    live.clear();
  };
}
