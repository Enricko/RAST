// Where each part of Control Panel → Security lives: five tabs, some with a
// second row of tabs. Older links name the parts, not the tabs, and keep
// working. No page here, so the tests can import it.

import type { PanelTab } from "./panel";

export interface SecurityTab extends PanelTab {
  /** The parts, in order; one part shows no second row. */
  parts: PanelTab[];
}

export const SECURITY_TABS: SecurityTab[] = [
  { id: "overview", label: "Overview", parts: [{ id: "overview", label: "Overview" }] },
  {
    id: "network",
    label: "Ports & Firewall",
    parts: [
      { id: "ports", label: "Ports" },
      { id: "firewall", label: "Firewall" },
    ],
  },
  {
    id: "names",
    label: "Domains",
    parts: [
      { id: "domains", label: "Domains" },
      { id: "certificate", label: "Certificates" },
    ],
  },
  {
    id: "signin",
    label: "Sign-in & Blocking",
    parts: [
      { id: "security", label: "Sign-in" },
      { id: "account", label: "2-factor & lockout" },
      { id: "protection", label: "Auto Block" },
      { id: "fail2ban", label: "fail2ban" },
    ],
  },
  {
    id: "expert",
    label: "Advanced",
    parts: [
      { id: "iptables", label: "iptables" },
      { id: "advanced", label: "CPU" },
    ],
  },
];

/** The part a link means, and the tab it is on. */
export function securityPlace(section: string | undefined): { tab: SecurityTab; part: string } {
  const wanted = section === "certificates" ? "certificate" : section === "autoblock" ? "protection" : section;
  for (const tab of SECURITY_TABS) {
    if (tab.parts.some((part) => part.id === wanted)) return { tab, part: wanted! };
  }
  const tab = SECURITY_TABS.find((entry) => entry.id === wanted) ?? SECURITY_TABS[0]!;
  return { tab, part: tab.parts[0]!.id };
}
