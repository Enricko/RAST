import assert from "node:assert/strict";
import { test } from "node:test";

import { addresses, deploySteps, envFrom, envNameProblem, mergeEnv, nameFrom, repositoryName, slugFrom, slugProblem, sourceText, summary, tookText, type ProjectView, type Release, type Stage } from "../src/apps/studio/model.ts";

const release: Release = { number: 5, state: "building", stage: "copy", kind: "", mode: "static", command: "", publicDir: "", error: null, files: true, createdBy: "a", createdAt: 0, finishedAt: null, commit: "" };
const server = { kind: "Laravel", mode: "server" as const, buildCommand: "composer install", command: "php -S 0.0.0.0:$PORT", publicDir: "" };
const app = { mode: "auto" as const, detected: server, live: null, nextDatabase: null, testCommand: "", beforeLive: "", promote: "auto" as const };
const steps = (p: Parameters<typeof deploySteps>[0], r: Partial<Release>): string =>
  deploySteps(p, { ...release, ...r })
    .map((s) => `${s.id}:${s.state}`)
    .join(" ");

test("a deployment's steps follow what the app has", () => {
  assert.equal(steps(app, {}), "copy:now build:next start:next check:next live:next");
  assert.equal(steps({ ...app, detected: { ...server, mode: "static" } }, { stage: "build" }), "copy:done build:now live:next");
  const all = { ...app, nextDatabase: { server: "server" as const, name: "shop" }, testCommand: "npm test", beforeLive: "migrate", promote: "manual" as const };
  assert.equal(steps(all, { stage: "test" }), "copy:done database:done build:done test:now start:next check:next staged:next before:next live:next");
  // A repository is looked at when it is deployed: the stage itself tells.
  const git = { ...app, detected: null };
  assert.equal(steps(git, { stage: "build" }), "copy:done build:now live:next");
  assert.equal(steps(git, { stage: "check" }), "copy:done build:done start:done check:now live:next");
});

test("a deployment says where it stopped, waits or is done", () => {
  assert.equal(steps(app, { state: "failed", stage: "build" }), "copy:done build:failed start:next check:next live:next");
  assert.equal(steps(app, { state: "staged", stage: "staged" }), "copy:done build:done start:done check:done staged:now live:next");
  assert.equal(steps(app, { state: "staged", stage: "promote" }), "copy:done build:done start:done check:done staged:now live:next");
  for (const stage of ["watch", "live", ""] as Stage[]) assert.equal(steps(app, { state: "ready", stage }), "copy:done build:done start:done check:done live:done", stage);
  // One from before stages were kept.
  assert.equal(steps(app, { stage: "" }), "copy:done build:now start:next check:next live:next");
});

test("an app's addresses start with the one to show people", () => {
  const domain = (name: string, state: "live" | "waiting") => ({ domain: name, state, detail: "", dns: { zone: null, nameservers: [], cloudflare: false, cname: null, addresses: [] }, record: null, createdAt: 0, checkedAt: null });
  const p = { slug: "shop", deployUrl: "/app/shop/", deployed: true, visibility: "public" as const, baseUrl: "https://shop.apps.example.com/", domains: [domain("soon.example.com", "waiting"), domain("shop.example.com", "live")] };
  const texts = (q: Parameters<typeof addresses>[0]): string[] => addresses(q, "https://rast.example.com").map((a) => a.text);
  assert.deepEqual(texts(p), ["shop.example.com", "shop.apps.example.com", "rast.example.com/app/shop"]);
  assert.equal(addresses(p, "https://rast.example.com/")[2]!.url, "https://rast.example.com/app/shop/");
  // Domains answer for everyone, so an app for some people has RAST's only.
  assert.deepEqual(texts({ ...p, visibility: "auth" }), ["rast.example.com/app/shop"]);
  assert.deepEqual(texts({ ...p, deployed: false }), []);
});

test("names and addresses are suggested from the folder or repository", () => {
  assert.equal(nameFrom("/projects/my-online_shop/"), "my online shop");
  assert.equal(nameFrom("https://github.com/you/api-shop.git"), "api shop");
  assert.equal(slugFrom(" My Online  Shop! 2 "), "my-online-shop-2");
  assert.equal(slugFrom("--a__b.."), "a-b");
  assert.equal(slugFrom("x".repeat(60)).length, 48);
  assert.equal(slugProblem("my-shop", ["other"]), "");
  assert.match(slugProblem("a", []), /two letters/);
  assert.match(slugProblem("API", []), /RAST uses/);
  assert.match(slugProblem("My Shop", ["my-shop"]), /Another app/);
  assert.equal(repositoryName("https://github.com/you/api.git"), "github.com/you/api");
  assert.equal(sourceText({ gitUrl: "", gitBranch: "", folder: "/projects/shop" }), "/projects/shop");
});

test("the list says how the apps are", () => {
  const apps = (...status: Array<ProjectView["status"]>) => status.map((one) => ({ status: one, staged: null }));
  assert.equal(summary(apps("running")), "1 app, which is live.");
  assert.equal(summary(apps("running", "running", "down", "new")), "4 apps: 2 are live, 1 is down, 1 is ready to deploy.");
  assert.equal(tookText({ createdAt: 0, finishedAt: 42_000 }, 99_000), "42 s");
  assert.equal(tookText({ createdAt: 0, finishedAt: null }, 125_000), "2 min 5 s");
});

test("pasted variables go over the ones there", () => {
  const rows = [
    { name: "APP_ENV", value: "local" },
    { name: "", value: "" },
    { name: "KEEP", value: "1" },
  ];
  assert.deepEqual(mergeEnv(rows, { APP_ENV: "production", KEEP: "1", NEW: "x" }), {
    rows: [
      { name: "APP_ENV", value: "production" },
      { name: "KEEP", value: "1" },
      { name: "NEW", value: "x" },
    ],
    added: 1,
    changed: 1,
  });
});

test("variables are checked before they are saved", () => {
  assert.deepEqual(envFrom([{ name: " A ", value: "1" }, { name: "", value: "" }]), { env: { A: "1" }, problem: null });
  assert.equal(envFrom([{ name: "", value: "x" }]).problem?.row, 0);
  assert.match(envFrom([{ name: "A", value: "1" }, { name: "A", value: "2" }]).problem!.text, /twice/);
  assert.match(envNameProblem("1A"), /letters/);
  assert.match(envNameProblem("PORT"), /RAST sets PORT/);
  assert.match(envNameProblem("RAST_X"), /RAST sets/);
  assert.equal(envNameProblem("_OK1"), "");
});
