// Control Panel → Security → iptables: every iptables rule, live. IPv4 or
// IPv6, the filter table (what is let in) or nat (port forwarding, Docker's
// published ports). Each chain is a row: its default policy and rules, and
// the chain a rule jumps to opens with one click. The built-in chains are
// open; those ufw, Docker, fail2ban or Tailscale made are folded until asked
// for. Read-only: ufw rules change in the Firewall tab, the rest belongs to
// the program that made it.

import { badge, type Tone } from "../../core/components";
import { h } from "../../core/dom";
import { formatCount } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { type FirewallReport, helperBanner, type IptChain, type IptRule, type Iptables, liveReport, plural, rawBlock } from "./firewall";
import { emptyList, expandRow, hint, panelSection } from "./panel";
import type { PanelContext } from "./security";

const OWNER_LABEL: Record<string, string> = {
  ufw: "ufw",
  docker: "Docker",
  fail2ban: "fail2ban",
  tailscale: "Tailscale",
  kubernetes: "Kubernetes",
  libvirt: "libvirt",
};

const TARGET_TONE: Record<string, Tone> = {
  ACCEPT: "ok",
  DROP: "error",
  REJECT: "error",
  LOG: "info",
  RETURN: "neutral",
  DNAT: "info",
  SNAT: "info",
  MASQUERADE: "info",
  REDIRECT: "info",
};

function chainSummary(chain: IptChain): string {
  const bits = [plural(chain.rules.length, "rule")];
  if (chain.owner) bits.push(`made by ${OWNER_LABEL[chain.owner] ?? chain.owner}`);
  if (!chain.builtin) bits.push(chain.references ? `used by ${plural(chain.references, "rule")}` : "not used");
  return bits.join(" · ");
}

function matchText(rule: IptRule): string {
  const bits: string[] = [];
  if (rule.states) bits.push(`state ${rule.states.toLowerCase()}`);
  if (rule.sourcePorts) bits.push(`from port ${rule.sourcePorts}`);
  bits.push(...rule.extra.filter((e) => !e.startsWith("log-prefix") || rule.target === "LOG"));
  return bits.join(" · ");
}

export async function renderIptablesPanel(p: PanelContext): Promise<() => void> {
  const { host } = p;
  let family: "v4" | "v6" = "v4";
  let table: "filter" | "nat" = "filter";
  let showAll = false;
  /** Open chains, as "v4:filter:INPUT". */
  const opened = new Set<string>(["v4:filter:INPUT", "v4:filter:FORWARD", "v6:filter:INPUT", "v6:filter:FORWARD", "v4:nat:PREROUTING"]);
  const keyOf = (name: string): string => `${family}:${family === "v6" ? "filter" : table}:${name}`;
  const body = h("div", {});
  host.append(body);

  function switcher<T extends string>(choices: Array<[T, string]>, current: T, pick: (value: T) => void): HTMLElement {
    return h(
      "div",
      { class: "syn-tabs is-small", role: "tablist" },
      ...choices.map(([value, label]) =>
        h(
          "button",
          {
            class: `syn-tab${value === current ? " is-active" : ""}`,
            type: "button",
            role: "tab",
            ariaSelected: value === current,
            onClick: () => {
              pick(value);
              draw(report.get());
            },
          },
          label,
        ),
      ),
    );
  }

  function openChain(name: string): void {
    opened.add(keyOf(name));
    const chains = current(report.get())?.chains ?? [];
    const chain = chains.find((c) => c.name === name);
    if (chain && chain.owner && !chain.builtin) showAll = true;
    draw(report.get());
    body.querySelector<HTMLElement>(`[data-chain="${CSS.escape(name)}"]`)?.scrollIntoView({ block: "start", behavior: "smooth" });
  }

  function ruleTable(chain: IptChain): HTMLElement {
    if (!chain.rules.length) return hint(chain.policy ? `No rules: the policy (${chain.policy}) decides.` : "No rules.");
    return h(
      "div",
      { class: "syn-table-wrap" },
      h(
        "table",
        { class: "syn-table ipt-table" },
        h(
          "thead",
          {},
          h("tr", {}, ...["#", "Target", "Protocol", "Source", "Destination", "Interface", "Ports", "Match", "Description"].map((label) => h("th", {}, label))),
        ),
        h(
          "tbody",
          {},
          ...chain.rules.map((rule, index) => {
            const target = rule.target
              ? rule.jump
                ? h("button", { class: "syn-link", type: "button", title: `Open chain ${rule.target}`, onClick: () => openChain(rule.target!) }, `→ ${rule.target}`)
                : badge(rule.target, TARGET_TONE[rule.target] ?? "neutral")
              : h("span", { class: "muted" }, "—");
            const iface = [rule.inInterface ? `in ${rule.inInterface}` : "", rule.outInterface ? `out ${rule.outInterface}` : ""].filter(Boolean).join(", ");
            const row = h(
              "tr",
              { title: rule.spec },
              h("td", { class: "small muted" }, String(index + 1)),
              h("td", { class: "sec-nowrap" }, target),
              h("td", {}, rule.protocol ?? h("span", { class: "muted" }, "All")),
              h("td", {}, rule.source ? h("code", {}, rule.source) : h("span", { class: "muted" }, "All")),
              h("td", {}, rule.destination ? h("code", {}, rule.destination) : h("span", { class: "muted" }, "All")),
              h("td", { class: "small" }, iface || h("span", { class: "muted" }, "All")),
              h("td", { class: "sec-nowrap" }, rule.ports ? h("code", {}, rule.ports) : h("span", { class: "muted" }, "All")),
              h("td", { class: "small muted" }, matchText(rule)),
              h("td", { class: "small muted" }, rule.comment ?? ""),
            );
            return row;
          }),
        ),
      ),
    );
  }

  function chainRow(chain: IptChain): HTMLElement {
    const policyTone = chain.policy === "DROP" || chain.policy === "REJECT" ? "ok" : "off";
    const row = expandRow({
      icon: h(
        "span",
        {},
        iconSvg(chain.owner === "docker" ? "docker" : chain.owner === "fail2ban" ? "shieldAlert" : "layers", 24),
        chain.builtin ? h("span", { class: `syn-item-badge is-${policyTone}` }, iconSvg(policyTone === "ok" ? "lock" : "check", 10)) : null,
      ),
      title: [chain.name, chain.policy ? h("span", { class: `syn-date is-${policyTone === "ok" ? "ok" : "off"}` }, ` - policy ${chain.policy}`) : ""],
      subtitle: [chainSummary(chain)],
      open: opened.has(keyOf(chain.name)),
      onToggle: (open) => {
        if (open) opened.add(keyOf(chain.name));
        else opened.delete(keyOf(chain.name));
      },
      detail: () => h("div", { class: "net-detail" }, ruleTable(chain)),
    });
    row.dataset.chain = chain.name;
    return row;
  }

  function current(v: FirewallReport): { ipt: Iptables; chains: IptChain[]; raw: string } | null {
    const ipt = family === "v4" ? v.iptables : v.ip6tables;
    if (!ipt) return null;
    const useNat = family === "v4" && table === "nat";
    return { ipt, chains: useNat ? ipt.nat : ipt.filter, raw: useNat ? ipt.natRaw : ipt.raw };
  }

  function draw(v: FirewallReport): void {
    const scroller = host.closest<HTMLElement>(".cp-content");
    const top = scroller?.scrollTop ?? 0;
    if (!v.helper) {
      body.replaceChildren(helperBanner(v));
      return;
    }
    const parts: Array<Node | null> = [];
    const choose = h(
      "div",
      { class: "ipt-switches" },
      switcher<"v4" | "v6">(
        [
          ["v4", "IPv4"],
          ["v6", "IPv6"],
        ],
        family,
        (value) => {
          family = value;
          if (value === "v6") table = "filter";
        },
      ),
      family === "v4"
        ? switcher<"filter" | "nat">(
            [
              ["filter", "Filter (what is let in)"],
              ["nat", "NAT (port forwarding)"],
            ],
            table,
            (value) => {
              table = value;
            },
          )
        : null,
    );
    parts.push(choose);
    const now = current(v);
    if (!now) {
      parts.push(
        v.nftables
          ? h("div", {}, hint("This server filters with nftables, without the iptables command. Its ruleset:"), rawBlock("nftables ruleset", v.nftables))
          : emptyList("iptables is not on this server."),
      );
      body.replaceChildren(...parts.filter((x): x is Node => x !== null));
      return;
    }
    const builtin = now.chains.filter((c) => c.builtin);
    const own = now.chains.filter((c) => !c.builtin && !c.owner);
    const made = now.chains.filter((c) => !c.builtin && c.owner);
    const owners = [...new Set(made.map((c) => OWNER_LABEL[c.owner!] ?? c.owner!))];
    const toggle = h("input", { type: "checkbox", class: "syn-checkbox" }) as HTMLInputElement;
    toggle.checked = showAll;
    toggle.addEventListener("change", () => {
      showAll = toggle.checked;
      draw(report.get());
    });
    const ruleCount = now.chains.reduce((sum, c) => sum + c.rules.length, 0);
    parts.push(
      panelSection(
        table === "nat" ? "NAT Chains" : "Chains",
        [
          h(
            "div",
            { class: "syn-toolbar" },
            h("span", { class: "small muted" }, `${plural(now.chains.length, "chain")} · ${plural(ruleCount, "rule")}`),
            made.length
              ? h(
                  "label",
                  { class: "syn-check syn-toolbar-end" },
                  toggle,
                  h("span", {}, `Show chains made by ${owners.join(", ")} (${formatCount(made.length)})`),
                )
              : null,
          ),
          h("div", { class: "syn-list", role: "list" }, ...[...builtin, ...own, ...(showAll ? made : [])].map(chainRow)),
        ],
        { aside: v.ufw ? h("span", { class: "small muted" }, `ufw ${v.ufw.active ? "on" : "off"}`) : null },
      ),
      hint(
        v.ufw
          ? "ufw writes most of these rules from the Firewall tab's list; Docker and fail2ban add their own. A rule's target opens the chain it jumps to."
          : "A rule's target opens the chain it jumps to.",
      ),
      rawBlock(`As iptables -S prints them (${plural(now.raw ? now.raw.split("\n").length : 0, "line")})`, now.raw || "—"),
      v.firewalld?.detail ? rawBlock("firewalld zone", v.firewalld.detail) : null,
      v.truncated ? hint("The answer was long, so the last lists are shortened.") : null,
    );
    // Folds keep their state across redraws.
    const wasOpen = [...body.querySelectorAll<HTMLDetailsElement>("details.sec-raw")].map((d) => d.open);
    body.replaceChildren(...parts.filter((x): x is Node => x !== null));
    body.querySelectorAll<HTMLDetailsElement>("details.sec-raw").forEach((d, i) => {
      d.open = wasOpen[i] ?? false;
    });
    if (scroller) scroller.scrollTop = top;
  }

  const report = await liveReport(p, draw);
  return () => report.stop();
}
