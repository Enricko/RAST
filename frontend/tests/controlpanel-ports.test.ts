import assert from "node:assert/strict";
import test from "node:test";

import { verdict } from "../src/apps/controlpanel/advisor-words";
import {
  everyoneHint,
  groupPorts,
  networkHint,
  NOBODY,
  portNumber,
  sameAccess,
  secondQuestion,
  SERVICES,
  whoLabel,
  whoSentence,
  type Access,
  type Net,
  type PortView,
} from "../src/apps/controlpanel/ports-logic";
import { PAGES, SEARCH } from "../src/apps/controlpanel/pages";
import { SECURITY_TABS, securityPlace } from "../src/apps/controlpanel/security-places";

const EVERYONE: Access = { network: true, tailscale: true, everyone: true };
const HOME: Access = { network: true, tailscale: false, everyone: false };
const net: Net = { lan: [{ interface: "wlo1", network: "192.168.1.0/24" }, { interface: "wlo1", network: "fd12::/64" }], tailscale: "tailscale0", uplinks: ["wlo1"], public: false };
const port = (more: Partial<PortView>): PortView => ({
  proto: "tcp", port: 80, name: "Web", program: null, container: null, listening: true, local: false, passing: false, docker: false,
  access: NOBODY, allowed: NOBODY, onlyTailscale: false, others: [], ruled: false, care: null, fixed: null, ...more,
});

test("who may use a port is said in words", () => {
  assert.equal(whoLabel(EVERYONE), "Everyone");
  assert.equal(whoLabel({ network: true, tailscale: true, everyone: false }), "My network + Tailscale");
  assert.equal(whoLabel(NOBODY), "Only this server");
  assert.equal(whoLabel(NOBODY, 2), "Certain addresses");
  assert.equal(whoSentence(HOME), "your network");
  assert.equal(networkHint(net), "192.168.1.0/24");
});

test("ports fall into open, closed, idle and local", () => {
  const groups = groupPorts([
    port({ port: 1, access: HOME }),
    port({ port: 2 }),
    port({ port: 3, others: [{ from: "10.0.0.7", comment: null }] }),
    port({ port: 4, listening: false, access: HOME }),
    port({ port: 5, local: true, access: EVERYONE }),
    port({ port: 6, proto: "udp", passing: true }),
  ]);
  const numbers = Object.fromEntries(Object.entries(groups).map(([id, list]) => [id, list.map((entry) => entry.port)]));
  assert.deepEqual(numbers, { open: [1, 3], closed: [2], idle: [4], local: [5] });
});

test("everyone means the internet only on a server with its own address", () => {
  assert.match(everyoneHint({ ...net, public: true }, 80), /internet/);
  assert.match(everyoneHint(net, 25565), /stop at your router.*port 25565/);
  assert.match(everyoneHint(net, null), /the port/);
});

test("closing the way in asks a second time, opening never does", () => {
  const ask = (more: Partial<Parameters<typeof secondQuestion>[0]>) => secondQuestion({ care: null, name: "Web", before: EVERYONE, after: NOBODY, you: false, ...more });
  assert.match(ask({ care: "ssh" }) ?? "", /nobody but this server/);
  assert.match(ask({ care: "ssh", after: HOME }) ?? "", /your network/);
  assert.match(ask({ care: "rast" }) ?? "", /using this port/);
  assert.match(ask({ you: true }) ?? "", /using this port/);
  assert.equal(ask({}), null);
  assert.equal(ask({ care: "ssh", before: HOME, after: EVERYONE }), null);
  assert.equal(ask({ care: "ssh", before: HOME, after: HOME }), null);
});

test("a choice that changes nothing is noticed", () => {
  assert.ok(sameAccess(HOME, { ...HOME }, net));
  assert.ok(!sameAccess(HOME, EVERYONE, net));
  // Without Tailscale its box says nothing.
  assert.ok(sameAccess(HOME, { ...HOME, tailscale: true }, { ...net, tailscale: null }));
});

test("port numbers are checked as typed", () => {
  assert.equal(portNumber(" 25565 "), 25565);
  for (const text of ["", "0", "65536", "22a", "-1", "8000:8100"]) assert.equal(portNumber(text), null, text);
  assert.equal(new Set(SERVICES.map((entry) => entry.id)).size, SERVICES.length);
});

test("Security has five tabs, and every older link still finds its part", () => {
  assert.equal(SECURITY_TABS.length, 5);
  const parts = SECURITY_TABS.flatMap((tab) => tab.parts.map((part) => part.id));
  assert.equal(new Set(parts).size, parts.length);
  for (const old of ["security", "account", "firewall", "iptables", "fail2ban", "protection", "certificate", "advanced"]) {
    assert.equal(securityPlace(old).part, old);
  }
  assert.equal(securityPlace("certificates").part, "certificate");
  assert.equal(securityPlace("autoblock").part, "protection");
  assert.equal(securityPlace(undefined).part, "overview");
  assert.equal(securityPlace("nonsense").part, "overview");
  // Clicking a tab opens its first part.
  assert.equal(securityPlace("signin").part, "security");
  // Search leads to parts that exist.
  assert.ok(PAGES.some((page) => page.id === "security"));
  for (const hit of SEARCH.filter((entry) => entry.tab === "security")) assert.ok(parts.includes(hit.section ?? ""), hit.label);
});

test("the overview sums up what it found", () => {
  assert.deepEqual(verdict([{ status: "ok" }, { status: "info" }]), { tone: "ok", text: "This server looks safe" });
  assert.equal(verdict([{ status: "warn" }]).text, "1 thing to fix");
  assert.equal(verdict([{ status: "warn" }, { status: "danger" }, { status: "danger" }]).text, "3 things to fix, 2 of them soon");
});
