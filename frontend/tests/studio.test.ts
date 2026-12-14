import assert from "node:assert/strict";
import test from "node:test";
import { canRollBack, domainFrom, domainSteps, formatEnv, fullDeployUrl, parseEnv, STUDIO_COMMANDS } from "../src/apps/studio/index";
import { overSsh, releaseState, shortCommit, type DomainSetup, type Release, type WebDomain } from "../src/apps/studio/model";

test("Web Apps formats /app/<slug> URLs and exposes AI control commands", () => {
  assert.equal(fullDeployUrl("https://rast.example.com/", "/app/portfolio/"), "https://rast.example.com/app/portfolio/");
  assert.equal(fullDeployUrl("https://rast.example.com", "app/demo/"), "https://rast.example.com/app/demo/");
  const ids = STUDIO_COMMANDS.map((c) => c.id);
  for (const id of ["project.create", "project.start", "project.deploy", "project.rollback", "project.package"]) assert.ok(ids.includes(id), id);
});

test(".env text is read as people write it", () => {
  const { env, bad } = parseEnv("# a comment\nA=1\nexport B = two words # why\nC=\"x\\ny # kept\"\nD='raw\\n'\nKEY=\"line 1\nline 2\"\nURL=mysql://u:p@h/db?a=b#frag\n\nnonsense\n");
  assert.deepEqual(env, { A: "1", B: "two words", C: "x\ny # kept", D: "raw\\n", KEY: "line 1\nline 2", URL: "mysql://u:p@h/db?a=b#frag" });
  assert.deepEqual(bad, ["nonsense"]);
});

test("variables survive being shown and saved again", () => {
  const env = { A: "", B: "a b", C: 'say "hi" \\ $x', D: "two\nlines\tand\r", E: "#1", F: "'q'", G: " padded " };
  assert.deepEqual(parseEnv(formatEnv(env)), { env, bad: [] });
});

test("only a kept, finished deployment that is not live can be rolled back to", () => {
  const release: Release = { number: 3, state: "ready", stage: "live", kind: "", mode: "static", command: "", publicDir: "", error: null, files: true, createdBy: "a", createdAt: 0, finishedAt: 1, commit: "" };
  assert.equal(canRollBack(release, 4), true);
  assert.equal(canRollBack(release, 3), false);
  assert.equal(canRollBack({ ...release, files: false }, 4), false);
  assert.equal(canRollBack({ ...release, state: "failed" }, 4), false);
});

test("a deployment says where it is, and where it stopped", () => {
  const release: Release = { number: 5, state: "building", stage: "test", kind: "", mode: "server", command: "", publicDir: "", error: null, files: true, createdBy: "a", createdAt: 0, finishedAt: null, commit: "" };
  assert.equal(releaseState(release, false), "Running the tests…");
  assert.equal(releaseState({ ...release, state: "failed" }, false), "Failed at the tests");
  assert.equal(releaseState({ ...release, state: "failed", stage: "before" }, false), "Failed at the command before it goes live");
  assert.equal(releaseState({ ...release, state: "failed", stage: "" }, false), "Failed");
  assert.equal(releaseState({ ...release, state: "ready", stage: "watch" }, true), "Live, watched for its first minutes");
  assert.equal(releaseState({ ...release, state: "ready", stage: "live" }, true), "Live");
  assert.equal(releaseState({ ...release, state: "ready", stage: "live" }, false), "Earlier");
  assert.equal(releaseState({ ...release, state: "staged", stage: "staged" }, false), "Waits for Promote");
  assert.equal(releaseState({ ...release, state: "staged", stage: "promote" }, false), "Promoting…");
  assert.equal(releaseState({ ...release, state: "staged", stage: "staged", files: false }, false), "Not promoted");
  assert.equal(releaseState({ ...release, state: "failed", stage: "promote" }, false), "Failed at the promotion");
});

test("a domain is read from what people paste", () => {
  assert.equal(domainFrom(" https://Shop.Example.com/cart?x=1 "), "shop.example.com");
  assert.equal(domainFrom("example.com."), "example.com");
  assert.equal(domainFrom("bücher.example"), "xn--bcher-kva.example");
  assert.equal(domainFrom("  "), "");
});

test("the steps follow from where the domain's DNS is", () => {
  const setup: DomainSetup = { target: { kind: "tunnel", value: "t" }, listen: "127.0.0.1:8722", listening: true, baseDomain: null };
  const domain: WebDomain = {
    domain: "shop.example.com",
    state: "waiting",
    detail: "",
    dns: { zone: "example.com", nameservers: ["ns1.registrar.example"], cloudflare: false, cname: null, addresses: [] },
    record: { kind: "CNAME", name: "shop", value: "t.cfargotunnel.com" },
    createdAt: 0,
    checkedAt: null,
  };
  const moving = domainSteps(domain, setup);
  assert.equal(moving.length, 3);
  assert.match(moving[1]!, /ns1\.registrar\.example/);
  assert.equal(domainSteps({ ...domain, dns: { ...domain.dns, cloudflare: true } }, setup).length, 1);
  const address: DomainSetup = { ...setup, target: { kind: "address", value: "203.0.113.9" } };
  assert.match(domainSteps({ ...domain, record: { kind: "A", name: "shop", value: "203.0.113.9" } }, address)[0]!, /ns1\.registrar\.example/);
  assert.deepEqual(domainSteps({ ...domain, state: "live" }, setup), []);
});

test("an app from Git shows its commit and whether it needs the deploy key", () => {
  assert.equal(shortCommit("0123456789abcdef0123456789abcdef01234567"), "0123456");
  assert.equal(overSsh("git@github.com:you/app.git"), true);
  assert.equal(overSsh("ssh://git@git.example.test/you/app.git"), true);
  assert.equal(overSsh("https://github.com/you/app.git"), false);
  assert.equal(overSsh(""), false);
});
