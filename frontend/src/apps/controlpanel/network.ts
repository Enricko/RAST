// Control Panel → Network: how this server is connected, as the system has
// it. Tabs General (name, gateway, DNS, proxy), Network Interface and Static
// Route, in the NAS style of Control Panel → Security. The system's own tools
// (netplan, NetworkManager) set the network up; this page shows it. It looks
// again every 5 seconds while it is visible, so cables, Wi-Fi and addresses
// show their changes, and each interface its live traffic.

import { apiErrorMessage } from "../../core/api";
import { banner, kvList } from "../../core/components";
import { h } from "../../core/dom";
import { formatBytes, formatDateTime, formatSpeed, formatTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { getRealtime } from "../../core/realtime";
import type { TabRenderContext } from "./common";
import { emptyList, expandRow, hint, panelSection, tabStrip, toolbar, toolButton, valueRow } from "./panel";

interface Gateway {
  family: "ipv4" | "ipv6";
  address: string;
  interface: string | null;
  metric: number | null;
  protocol: string | null;
}

interface DnsServer {
  address: string;
  interface: string | null;
  source: string | null;
}

interface ProxySetting {
  name: string;
  value: string;
  from: string;
}

interface Address {
  family: "ipv4" | "ipv6";
  address: string;
  prefix: number;
  dynamic: boolean;
  scope: string;
}

interface Wifi {
  ssid: string | null;
  signalDbm: number | null;
  frequencyMhz: number | null;
  rxBitrate: string | null;
  txBitrate: string | null;
}

type Kind = "ethernet" | "wifi" | "vpn" | "bridge" | "bond" | "vlan" | "docker" | "container" | "virtual" | "loopback";

interface Interface {
  name: string;
  kind: Kind;
  state: "connected" | "disconnected" | "off";
  operstate: string;
  mac: string | null;
  mtu: number | null;
  speedMbps: number | null;
  addresses: Address[];
  dhcp: boolean;
  master: string | null;
  altNames: string[];
  driver: string | null;
  vendor: string | null;
  model: string | null;
  networkFile: string | null;
  wifi: Wifi | null;
  rxBytes: number;
  txBytes: number;
}

interface Route {
  destination: string;
  gateway: string | null;
  interface: string | null;
  protocol: string | null;
  scope: string | null;
  metric: number | null;
  source: string | null;
  linkDown: boolean;
  kind: string | null;
}

interface NetworkView {
  checkedAt: number;
  hostname: string;
  searchDomains: string[];
  gateways: Gateway[];
  dns: DnsServer[];
  dnsSource: string | null;
  proxy: ProxySetting[];
  manager: string | null;
  configFiles: string[];
  interfaces: Interface[];
  routes: Route[];
  routes6: Route[];
  problems: string[];
}

const TABS = [
  { id: "general", label: "General" },
  { id: "interface", label: "Network Interface" },
  { id: "route", label: "Static Route" },
];

const POLL_MS = 5_000;

const KIND_LABEL: Record<Kind, string> = {
  ethernet: "Ethernet",
  wifi: "Wi-Fi",
  vpn: "VPN tunnel",
  bridge: "Bridge",
  bond: "Bond",
  vlan: "VLAN",
  docker: "Docker network",
  container: "Container link",
  virtual: "Virtual",
  loopback: "Loopback (this machine)",
};

const KIND_ICON: Record<Kind, string> = {
  ethernet: "network",
  wifi: "wifi",
  vpn: "lock",
  bridge: "share",
  bond: "layers",
  vlan: "layers",
  docker: "docker",
  container: "box",
  virtual: "layers",
  loopback: "monitor",
};

/** Docker networks and container links: folded away until asked for. */
const isExtra = (kind: Kind): boolean => kind === "docker" || kind === "container" || kind === "loopback";

const PROTOCOL_LABEL: Record<string, string> = {
  dhcp: "DHCP",
  kernel: "Interface network",
  static: "Static",
  boot: "Set at start",
  ra: "Router advertisement",
  redirect: "Redirect",
};

function stateText(i: Interface): string {
  if (i.kind === "docker") return i.state === "connected" ? "In use" : "No containers attached";
  if (i.state === "connected") return "Connected";
  if (i.state === "off") return "Turned off";
  if (i.kind === "ethernet") return "No cable";
  if (i.kind === "wifi") return "Not connected to a network";
  return "Waiting for a link";
}

function stateMark(i: Interface): "ok" | "warn" | "off" {
  return i.state === "connected" ? "ok" : "off";
}

function speedText(mbps: number): string {
  return mbps >= 1000 ? `${mbps / 1000} Gbit/s` : `${mbps} Mbit/s`;
}

function signalText(dbm: number): string {
  const quality = dbm >= -50 ? "excellent" : dbm >= -60 ? "good" : dbm >= -70 ? "fair" : "weak";
  return `${dbm} dBm (${quality})`;
}

const cidr = (a: Address): string => `${a.address}/${a.prefix}`;
const globalAddresses = (i: Interface, family: "ipv4" | "ipv6"): Address[] =>
  i.addresses.filter((a) => a.family === family && (family === "ipv4" || a.scope === "global"));

export async function renderNetworkTab(tab: TabRenderContext): Promise<() => void> {
  const { ctx, host, actions } = tab;
  host.replaceChildren();
  let view = await ctx.api.get<NetworkView>("/api/network");
  let previous: { at: number; bytes: Map<string, [number, number]> } | null = null;
  const rates = new Map<string, [number, number]>();
  let current = TABS.some((t) => t.id === tab.section) ? (tab.section as string) : "general";
  let showExtra = false;
  const opened = new Set<string>();
  let disposed = false;
  let loading = false;

  const checked = h("span", { class: "small muted" });
  const refreshButton = toolButton("Refresh", () => void reload(true), {
    icon: "refresh",
  });
  actions.replaceChildren(checked, refreshButton);
  const body = h("div", { class: "syn-body" });
  const strip = tabStrip(TABS, current, (id) => {
    current = id;
    strip.set(id);
    ctx.saveState({ tab: "network", section: id });
    draw();
  });
  host.append(h("div", { class: "syn-page" }, strip.el, body));

  function takeRates(next: NetworkView): void {
    const bytes = new Map(next.interfaces.map((i) => [i.name, [i.rxBytes, i.txBytes] as [number, number]]));
    if (previous) {
      const seconds = (next.checkedAt - previous.at) / 1000;
      rates.clear();
      if (seconds > 0.5) {
        for (const [name, [rx, tx]] of bytes) {
          const before = previous.bytes.get(name);
          if (before && rx >= before[0] && tx >= before[1]) rates.set(name, [(rx - before[0]) / seconds, (tx - before[1]) / seconds]);
        }
      }
    }
    previous = { at: next.checkedAt, bytes };
  }

  async function reload(byHand = false): Promise<void> {
    if (loading || disposed) return;
    loading = true;
    refreshButton.disabled = true;
    try {
      const next = await ctx.api.get<NetworkView>("/api/network");
      if (disposed) return;
      takeRates(next);
      view = next;
      draw();
    } catch (error) {
      if (byHand && !disposed) ctx.toast.error(apiErrorMessage(error));
    } finally {
      loading = false;
      refreshButton.disabled = false;
    }
  }

  function draw(): void {
    checked.textContent = `Checked ${formatTime(view.checkedAt)}`;
    checked.title = formatDateTime(view.checkedAt);
    const scroller = host.closest<HTMLElement>(".cp-content");
    const top = scroller?.scrollTop ?? 0;
    const problems = view.problems.length
      ? banner({
          kind: "warn",
          title: "Part of the network could not be read",
          message: view.problems.join(" · "),
        })
      : null;
    const parts = current === "interface" ? interfacesTab() : current === "route" ? routesTab() : generalTab();
    body.replaceChildren(...(problems ? [problems] : []), ...parts);
    if (scroller) scroller.scrollTop = top;
  }

  // ---- General ------------------------------------------------------------------

  function generalTab(): HTMLElement[] {
    const v = view;
    const where = (g: Gateway): string =>
      [g.interface ? `on ${g.interface}` : "", g.protocol ? (PROTOCOL_LABEL[g.protocol] ?? g.protocol) : ""].filter(Boolean).join(", ");
    const gateways4 = v.gateways.filter((g) => g.family === "ipv4");
    const gateways6 = v.gateways.filter((g) => g.family === "ipv6");
    const gatewayValue = (list: Gateway[]): Node =>
      list.length
        ? h(
            "span",
            { class: "net-lines" },
            ...list.map((g) => h("span", {}, h("code", {}, g.address), where(g) ? h("span", { class: "muted" }, ` (${where(g)})`) : null)),
          )
        : h("span", { class: "muted" }, "Local networks only");
    const dnsLabel = (index: number): string => (index === 0 ? "Preferred DNS server" : index === 1 ? "Alternative DNS server" : "DNS server");
    const proxyRows = v.proxy.length
      ? v.proxy.map((p) =>
          valueRow(p.name, h("span", {}, h("code", {}, p.value), h("span", { class: "muted" }, ` (${p.from === "RAST" ? "RAST's environment" : p.from})`))),
        )
      : [valueRow("Proxy", "Direct connection")];
    const managerLabel = v.manager === "netplan" ? "netplan (systemd-networkd)" : (v.manager ?? "The system's own tools");
    return [
      panelSection("General", [
        valueRow("Server name", h("code", {}, v.hostname || "—")),
        valueRow("Default gateway", gatewayValue(gateways4)),
        gateways6.length ? valueRow("IPv6 default gateway", gatewayValue(gateways6)) : null,
      ]),
      panelSection("DNS Server", [
        ...(v.dns.length
          ? v.dns.map((d, index) =>
              valueRow(
                dnsLabel(index),
                h(
                  "span",
                  {},
                  h("code", {}, d.address),
                  d.interface ? h("span", { class: "muted" }, ` (from ${d.interface}${d.source ? `, ${d.source}` : ""})`) : null,
                ),
              ),
            )
          : [valueRow("DNS server", h("span", { class: "muted" }, "None listed"))]),
        v.searchDomains.length ? valueRow("Search domains", v.searchDomains.join(", ")) : null,
        v.dnsSource ? hint(`From ${v.dnsSource}.`) : null,
      ]),
      panelSection("Proxy", [
        ...proxyRows,
        hint("Proxy settings RAST uses for its own downloads (updates, App Center), from its environment and /etc/environment."),
      ]),
      panelSection("Configuration", [
        valueRow("Set up by", managerLabel),
        v.configFiles.length ? valueRow("Files", h("span", { class: "net-lines" }, ...v.configFiles.map((f) => h("code", {}, `/etc/netplan/${f}`)))) : null,
        hint(
          v.manager === "netplan"
            ? "These pages show the network as the server has it. Changes go in the files above (in Terminal, then sudo netplan apply); the pages follow within seconds."
            : "These pages show the network as the server has it, and follow its changes within seconds.",
        ),
      ]),
    ];
  }

  // ---- Network Interface -----------------------------------------------------------

  function rateText(name: string): string | null {
    const rate = rates.get(name);
    if (!rate) return null;
    return `↓ ${formatSpeed(rate[0])}  ↑ ${formatSpeed(rate[1])}`;
  }

  function subtitle(i: Interface): string {
    const bits: string[] = [];
    if (i.kind === "docker" || i.kind === "vpn" || i.kind === "bridge" || i.kind === "bond" || i.kind === "vlan") bits.push(KIND_LABEL[i.kind]);
    const v4 = globalAddresses(i, "ipv4");
    const v6 = globalAddresses(i, "ipv6");
    if (v4.length) bits.push(v4.map(cidr).join(", "));
    else if (v6.length) bits.push(v6.map(cidr).join(", "));
    if (i.dhcp && i.kind !== "container") bits.push("DHCP");
    if (i.wifi?.ssid) bits.push(i.wifi.ssid);
    if (i.speedMbps) bits.push(speedText(i.speedMbps));
    else if (i.wifi?.txBitrate && i.state === "connected") bits.push(i.wifi.txBitrate);
    if (i.master) bits.push(`part of ${i.master}`);
    if (!bits.length || (bits.length === 1 && i.kind === "ethernet")) bits.unshift(KIND_LABEL[i.kind]);
    const rate = i.state === "connected" ? rateText(i.name) : null;
    if (rate) bits.push(rate);
    return bits.join(" · ");
  }

  function interfaceDetail(i: Interface): HTMLElement {
    const lines = (list: Address[]): Node | null => (list.length ? h("span", { class: "net-lines" }, ...list.map((a) => h("code", {}, cidr(a)))) : null);
    const v4 = i.addresses.filter((a) => a.family === "ipv4");
    const v6 = i.addresses.filter((a) => a.family === "ipv6");
    const rate = rateText(i.name);
    const hardware = [i.vendor, i.model].filter(Boolean).join(" ");
    return h(
      "div",
      { class: "net-detail" },
      kvList(
        (
          [
            ["Type", KIND_LABEL[i.kind]],
            ["Status", stateText(i)],
            ["IPv4 address", lines(v4)],
            ["IPv6 address", lines(v6)],
            ["Obtained", i.addresses.length && i.kind !== "container" && i.kind !== "loopback" ? (i.dhcp ? "Automatically (DHCP)" : "Set by hand") : null],
            ["Wi-Fi network", i.wifi?.ssid ?? null],
            ["Signal", i.wifi?.signalDbm != null ? signalText(i.wifi.signalDbm) : null],
            [
              "Frequency",
              i.wifi?.frequencyMhz
                ? `${(i.wifi.frequencyMhz / 1000)
                    .toFixed(i.wifi.frequencyMhz % 1000 === 0 ? 0 : 3)
                    .replace(/0+$/, "")
                    .replace(/\.$/, "")} GHz`
                : null,
            ],
            ["Link speed", i.speedMbps ? speedText(i.speedMbps) : i.wifi?.txBitrate ? `${i.wifi.txBitrate} send, ${i.wifi.rxBitrate ?? "—"} receive` : null],
            ["MAC address", i.mac ? h("code", {}, i.mac) : null],
            ["MTU", i.mtu ? String(i.mtu) : null],
            ["Traffic now", i.state === "connected" ? rate : null],
            ["Received", formatBytes(i.rxBytes)],
            ["Sent", formatBytes(i.txBytes)],
            ["Part of", i.master],
            ["Hardware", hardware || null],
            ["Driver", i.driver],
            ["Other names", i.altNames.length ? i.altNames.join(", ") : null],
            ["Set up by", i.networkFile ? h("code", {}, i.networkFile) : null],
          ] as Array<[string, Node | string | null]>
        ).filter(([, value]) => value !== null && value !== ""),
      ),
    );
  }

  function interfaceRow(i: Interface): HTMLElement {
    const mark = stateMark(i);
    const icon = i.kind === "wifi" && i.state !== "connected" ? "wifiOff" : KIND_ICON[i.kind];
    return expandRow({
      icon: h("span", {}, iconSvg(icon, 24), h("span", { class: `syn-item-badge is-${mark}` }, iconSvg(mark === "ok" ? "check" : "close", 10))),
      title: [i.name, h("span", { class: `syn-date is-${mark === "ok" ? "ok" : "off"}` }, ` - ${stateText(i)}`)],
      subtitle: [subtitle(i)],
      open: opened.has(i.name),
      detail: () => interfaceDetail(i),
      onToggle: (open) => {
        if (open) opened.add(i.name);
        else opened.delete(i.name);
      },
    });
  }

  function interfacesTab(): HTMLElement[] {
    const main = view.interfaces.filter((i) => !isExtra(i.kind));
    const extra = view.interfaces.filter((i) => isExtra(i.kind));
    const toggle = h("input", {
      type: "checkbox",
      class: "syn-checkbox",
    }) as HTMLInputElement;
    toggle.checked = showExtra;
    toggle.addEventListener("change", () => {
      showExtra = toggle.checked;
      draw();
    });
    const list = [...main, ...(showExtra ? extra : [])];
    return [
      toolbar(
        h("label", { class: "syn-check syn-toolbar-end" }, toggle, h("span", {}, `Show Docker networks, container links and loopback (${extra.length})`)),
      ),
      list.length ? h("div", { class: "syn-list", role: "list" }, ...list.map(interfaceRow)) : emptyList("No network interfaces to show."),
      hint("Live traffic updates every few seconds while this page is open."),
    ];
  }

  // ---- Static Route ------------------------------------------------------------------

  function routeTable(routes: Route[]): HTMLElement {
    if (!routes.length) return emptyList("No routes.");
    return h(
      "div",
      { class: "syn-table-wrap" },
      h(
        "table",
        { class: "syn-table" },
        h("thead", {}, h("tr", {}, ...["Destination", "Gateway", "Interface", "Metric", "Origin"].map((label) => h("th", {}, label)))),
        h(
          "tbody",
          {},
          ...routes.map((r) =>
            h(
              "tr",
              { class: r.linkDown ? "is-dim" : "" },
              h(
                "td",
                {},
                h("code", {}, r.destination === "default" ? "Default" : r.destination),
                r.kind ? h("span", { class: "muted" }, ` (${r.kind})`) : null,
              ),
              h("td", {}, r.gateway ? h("code", {}, r.gateway) : h("span", { class: "muted" }, "Direct")),
              h("td", {}, r.interface ?? "—", r.linkDown ? h("span", { class: "muted" }, " (link down)") : null),
              h("td", {}, r.metric != null ? String(r.metric) : "—"),
              h("td", {}, r.protocol ? (PROTOCOL_LABEL[r.protocol] ?? r.protocol) : "—"),
            ),
          ),
        ),
      ),
    );
  }

  function routesTab(): HTMLElement[] {
    const linkLocal = view.routes6.filter(
      (r) => r.destination.startsWith("fe80:") || r.destination.startsWith("ff00:") || r.destination.startsWith("multicast"),
    );
    const routes6 = view.routes6.filter((r) => !linkLocal.includes(r));
    const linkLocalNote = linkLocal.length
      ? hint(`Plus the link-local network (fe80::/64) on ${linkLocal.length} interface${linkLocal.length === 1 ? "" : "s"}.`)
      : null;
    return [
      panelSection("IPv4", [routeTable(view.routes)]),
      panelSection("IPv6", [routeTable(routes6), linkLocalNote], {
        collapsible: true,
        open: routes6.length > 0,
      }),
      hint("The main routing table. Static routes come from the routes: entries in /etc/netplan; VPNs such as Tailscale keep their own tables."),
    ];
  }

  // ---- Live ----------------------------------------------------------------------------

  takeRates(view);
  draw();
  const poll = window.setInterval(() => {
    if (document.visibilityState === "visible") void reload();
  }, POLL_MS);
  const stopResync = getRealtime(ctx.events).onResync(() => void reload());
  // A first rate shortly after opening, instead of after a whole poll.
  const first = window.setTimeout(() => void reload(), 1_500);
  return () => {
    disposed = true;
    window.clearInterval(poll);
    window.clearTimeout(first);
    stopResync();
  };
}
