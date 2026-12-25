import assert from "node:assert/strict";
import test from "node:test";

import { domainStatus, domainSteps, typedDomain, WHO, whoWords, zoneOf, type ServerDomain } from "../src/apps/controlpanel/domains-logic";

const domain = (more: Partial<ServerDomain> & { stop?: ServerDomain["dns"]["stop"] }): ServerDomain => ({
  domain: "notes.example.com", label: "Notes", port: 3080, who: "accounts", enabled: true, state: "waiting", detail: "", record: null, running: true, checkedAt: 1,
  ...more, dns: { zone: "example.com", cloudflare: true, stop: more.stop ?? "none" },
});

test("a row says in two words how a domain stands", () => {
  assert.deepEqual(domainStatus(domain({ state: "live" })), { tone: "ok", text: "Open" });
  assert.equal(domainStatus(domain({ state: "live", running: false })).text, "Program stopped");
  assert.equal(domainStatus(domain({ state: "live", running: null })).text, "Open");
  assert.equal(domainStatus(domain({ state: "live", enabled: false })).text, "Off");
  assert.equal(domainStatus(domain({ checkedAt: null })).text, "Checking…");
  assert.equal(domainStatus(domain({ stop: "record" })).text, "Waits for DNS");
  assert.equal(domainStatus(domain({ state: "insecure", stop: "certificate" })).text, "Waits for HTTPS");
  assert.equal(domainStatus(domain({ stop: "rule" })).tone, "error");
});

test("the steps are done up to where the way stops", () => {
  const states = (more: Parameters<typeof domain>[0]) => domainSteps(domain(more), true).map((step) => step.state).join(" ");
  assert.equal(states({ state: "live" }), "done done done done");
  assert.equal(states({ state: "live", running: false }), "done done done stop");
  assert.equal(states({ stop: "record" }), "stop later later later");
  assert.equal(states({ stop: "tunnel" }), "done stop later later");
  assert.equal(states({ state: "insecure", stop: "certificate" }), "done done stop later");
  // Not checked yet.
  assert.equal(states({ checkedAt: null }), "later later later later");
  assert.match(domainSteps(domain({}), true)[1]!.label, /Tunnel/);
  assert.match(domainSteps(domain({}), false)[1]!.label, /This server/);
});

test("a pasted address becomes a domain", () => {
  assert.equal(typedDomain(" https://Notes.Example.com:8443/path?x=1 "), "notes.example.com");
  assert.equal(typedDomain("notes.example.com."), "notes.example.com");
  assert.equal(typedDomain("notes"), "notes");
  assert.equal(zoneOf("a.shop.example.com", ["example.com", "shop.example.com"]), "shop.example.com");
  assert.equal(zoneOf("badexample.com", ["example.com"]), null);
  assert.equal(new Set(WHO.map((entry) => entry.value)).size, 3);
  assert.equal(whoWords("network"), "My network and Tailscale");
});
