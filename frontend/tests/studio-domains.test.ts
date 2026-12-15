import assert from "node:assert/strict";
import { test } from "node:test";

import { dnsProvider, domainTodo, domainWay, isBareDomain, tunnelTodo, waitsFor, type DomainSetup, type DomainStop, type Tunnel, type WebDomain } from "../src/apps/studio/model.ts";

const ID = "1b2c3d4e-0000-4000-8000-123456789abc";
const tunnel: Tunnel = { id: ID, connected: true, others: "http://127.0.0.1:8722", passes: true, dashboard: false };
const setup: DomainSetup = { target: { kind: "tunnel", value: ID }, chosen: false, tunnel, listen: "127.0.0.1:8722", listening: true, baseDomain: null, base: null, cloudflare: false };
const byAddress: DomainSetup = { ...setup, target: { kind: "address", value: "203.0.113.9" }, chosen: true, tunnel: null };

function domain(name: string, stop: DomainStop, dns: Partial<WebDomain["dns"]> = {}, rest: Partial<WebDomain> = {}): WebDomain {
  return {
    domain: name,
    state: "waiting",
    detail: "",
    dns: { zone: "example.com", nameservers: ["ana.ns.cloudflare.com", "bob.ns.cloudflare.com"], cloudflare: true, cname: null, addresses: [], rule: null, ...dns, stop },
    record: { kind: "CNAME", name: "shop", value: `${ID}.cfargotunnel.com` },
    createdAt: 0,
    checkedAt: 1,
    ...rest,
  };
}
const way = (d: WebDomain, now = setup): string => domainWay(d, now).map((step) => `${step.label}:${step.state}`).join(" | ");

test("the way to a domain shows how far it is there", () => {
  assert.equal(way(domain("shop.example.com", "record")), "DNS at Cloudflare:done | DNS record:todo | Tunnel to RAST:next | HTTPS:next");
  assert.equal(way(domain("shop.example.com", "rule")), "DNS at Cloudflare:done | DNS record:done | Tunnel to RAST:todo | HTTPS:next");
  assert.equal(way(domain("shop.example.com", "certificate")), "DNS at Cloudflare:done | DNS record:done | Tunnel to RAST:done | HTTPS:todo");
  // Not looked at yet: nothing is known of it.
  assert.equal(way(domain("shop.example.com", "none")), "DNS at Cloudflare:next | DNS record:next | Tunnel to RAST:next | HTTPS:next");
  assert.equal(way(domain("shop.example.com", "none", {}, { state: "live" })), "DNS at Cloudflare:done | DNS record:done | Tunnel to RAST:done | HTTPS:done");
  assert.match(way(domain("nowhere.example", "name")), /^Domain registered:todo \| DNS at Cloudflare:next/);
  // Without a tunnel the DNS can be anywhere, and a web server hands names on.
  assert.equal(way(domain("shop.example.com", "server"), byAddress), "DNS record:done | Web server to RAST:todo | HTTPS:next");
  assert.equal(waitsFor(domain("shop.example.com", "nameservers")), "Waits for its DNS to be at Cloudflare");
});

test("a domain bought elsewhere is told how to come to Cloudflare", () => {
  const todo = domainTodo(domain("tokoku.com", "nameservers", { zone: "tokoku.com", cloudflare: false, nameservers: ["ns1.domaincontrol.com", "ns2.domaincontrol.com"] }), setup);
  assert.equal(todo.steps.length, 2);
  assert.match(todo.steps[0]!, /Add tokoku\.com to the Cloudflare account/);
  assert.match(todo.steps[1]!, /GoDaddy.*ns1\.domaincontrol\.com and ns2\.domaincontrol\.com/);
  assert.match(todo.note, /e-mail/);
  assert.equal(todo.cloudflare, "domains");
  assert.equal(todo.record, false);
  assert.equal(dnsProvider(["NS1.DNS-PARKING.COM"]), "Hostinger");
  assert.equal(dnsProvider(["ns1.nobody-knows.example"]), "");
});

test("a missing record is shown to add, and a wrong one to change", () => {
  const missing = domainTodo(domain("shop.example.com", "record"), setup);
  assert.equal(missing.record, true);
  assert.match(missing.steps[0]!, /^At Cloudflare, add this record, with its proxy on/);
  assert.match(domainTodo(domain("shop.example.com", "record", { addresses: ["192.0.2.1"] }), setup).steps[0]!, /change the record to this one/);
  // The right record with its proxy off needs no other record.
  const grey = domainTodo(domain("shop.example.com", "record", { cname: `${ID}.cfargotunnel.com` }), setup);
  assert.equal(grey.record, false);
  assert.match(grey.steps[0]!, /orange cloud/);
  // Where the domain's DNS is, by name when RAST knows it.
  const away = domainTodo(domain("shop.example.com", "record", { cloudflare: false, nameservers: ["ns1.rumahweb.com"] }, { record: { kind: "A", name: "shop", value: "203.0.113.9" } }), byAddress);
  assert.match(away.steps[0]!, /^At Rumahweb, add this record\.$/);
  assert.equal(away.cloudflare, null);
  // A bare domain cannot have a CNAME everywhere.
  const bare = domainTodo(domain("example.com", "record", { cloudflare: false, nameservers: [] }, { record: { kind: "CNAME", name: "@", value: "home.example.net" } }), { ...byAddress, target: { kind: "hostname", value: "home.example.net" } });
  assert.match(bare.note, /ALIAS/);
});

test("a name the tunnel sends elsewhere says where its rule is", () => {
  const d = domain("drive.example.com", "rule", { rule: "http://127.0.0.1:8095" });
  const here = domainTodo(d, setup);
  assert.match(here.steps[0]!, /Take drive\.example\.com out of the tunnel's rules/);
  assert.match(here.note, /http:\/\/127\.0\.0\.1:8095 keeps running/);
  assert.deepEqual(here.lines.map((line) => line.text), ["sudo systemctl restart cloudflared"]);
  const kept = domainTodo(d, { ...setup, tunnel: { ...tunnel, dashboard: true } });
  assert.match(kept.steps[0]!, /In Cloudflare, open the tunnel's Routes/);
  assert.equal(kept.cloudflare, "tunnels");
  assert.deepEqual(kept.lines, []);
  // A record that is missing too comes first, and the rule is not forgotten.
  const both = domainTodo(domain("drive.example.com", "record", { rule: "http://127.0.0.1:8095" }), setup);
  assert.equal(both.steps.length, 2);
  assert.match(both.steps[1]!, /own rules too/);
});

test("a tunnel that does not reach RAST says what to change", () => {
  assert.equal(tunnelTodo(setup), null);
  assert.match(tunnelTodo({ ...setup, tunnel: { ...tunnel, connected: false } })!.steps[0]!, /not connected/);
  const closed = { ...setup, tunnel: { ...tunnel, passes: false, others: "http_status:404" } };
  assert.equal(tunnelTodo(closed)!.lines[0]!.text, "- service: http://127.0.0.1:8722");
  assert.deepEqual(tunnelTodo({ ...closed, tunnel: { ...closed.tunnel, dashboard: true } })!.lines, [{ label: "Service", text: "http://127.0.0.1:8722" }]);
  assert.match(tunnelTodo({ ...setup, tunnel: null })!.steps[0]!, /does not see the tunnel run/);
  // One that was written down by hand may run on another machine.
  assert.equal(tunnelTodo({ ...setup, chosen: true, tunnel: null }), null);
  assert.equal(tunnelTodo(byAddress), null);
  // Put right after the domain was looked at last.
  assert.match(domainTodo(domain("shop.example.com", "tunnel"), setup).steps[0]!, /Check the domain again/);
});

test("a name too deep for the free certificate gets one that fits", () => {
  const deep = domainTodo(domain("a.shop.example.com", "certificate"), setup);
  assert.match(deep.steps[0]!, /such as a-shop\.example\.com/);
  assert.match(domainTodo(domain("apps.example.com", "certificate"), setup, true).steps[0]!, /Choose example\.com itself/);
  assert.match(domainTodo(domain("shop.example.com", "certificate"), setup).steps[0]!, /by itself/);
});

test("only a bare domain brings www along", () => {
  for (const name of ["tokoku.com", "tokoku.co.id", "toko.or.id", "example.org"]) assert.equal(isBareDomain(name), true, name);
  for (const name of ["shop.tokoku.com", "www.tokoku.co.id", "com", "", "tokoku.", "a.b.com"]) assert.equal(isBareDomain(name), false, name);
});
