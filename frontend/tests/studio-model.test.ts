import assert from "node:assert/strict";
import { test } from "node:test";

import {
  addresses,
  deploySteps,
  envFrom,
  envNameProblem,
  envOf,
  exampleOf,
  forVisitors,
  isSecret,
  nameFrom,
  rebaseEnv,
  repositoryName,
  sameEnv,
  slugFrom,
  slugProblem,
  sourceText,
  statusLine,
  summary,
  tookText,
  type EnvFile,
  type ProjectView,
  type Release,
  type Stage,
} from "../src/apps/studio/model.ts";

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
  const domain = (name: string, state: "live" | "waiting") => ({ domain: name, state, detail: "", dns: { zone: null, nameservers: [], cloudflare: false, cname: null, addresses: [], rule: null, stop: "none" as const }, record: null, createdAt: 0, checkedAt: null });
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
  const apps = (...status: Array<ProjectView["status"]>) => status.map((one) => ({ status: one }));
  assert.equal(summary(apps("running")), "1 app: 1 live.");
  assert.equal(summary(apps("running", "running", "down", "new")), "4 apps: 2 live, 1 needs a look.");
  assert.equal(summary(apps("deploying", "failed", "down")), "3 apps: 0 live, 1 being deployed, 2 need a look.");
  const text = (one: { createdAt: number; finishedAt: number | null }, now: number): string => tookText(one, now).replaceAll("\u00a0", " ");
  assert.equal(text({ createdAt: 0, finishedAt: 42_000 }, 99_000), "42 s");
  assert.equal(text({ createdAt: 0, finishedAt: null }, 125_000), "2 min 5 s");
});

test("an app's line says what waits for someone", () => {
  const p = { status: "running" as const, latest: release, staged: null, pending: false };
  assert.equal(statusLine(p), "Live");
  assert.equal(statusLine({ ...p, pending: true }), "Live, changes wait");
  assert.equal(statusLine({ ...p, pending: true, staged: release }), "Live, one waits");
  // Changes wait for an app that is stopped too, but that is not what matters.
  assert.equal(statusLine({ ...p, status: "stopped", pending: true }), "Stopped");
  assert.equal(statusLine({ ...p, status: "deploying" }), "Copying…");
});

const file = (name: string, text: string | null): EnvFile => ({ name, modifiedAt: 0, text, problem: text === null ? "It is a folder." : null });

test("a project's .env files are read in their own order", () => {
  const files = [file(".env", "Z=1\nA=2\n# C=3\n"), file(".env.example", "Z=\nA=\nB=\n"), file(".env.production", "A=9\n")];
  assert.deepEqual(Object.keys(envOf(files)!), ["Z", "A"]);
  assert.equal(envOf(files, ".env.production")!.A, "9");
  assert.equal(envOf(files, ".env.local"), null);
  assert.equal(envOf([file(".env", null)]), null);
  assert.equal(exampleOf(files)?.name, ".env.example");
  assert.equal(exampleOf([file(".env.example", null), file(".env.sample", "A=")])?.name, ".env.sample");
  assert.equal(exampleOf([file(".env.examples", "A=")]), null);
});

test("settings for a developer's computer get what visitors need", () => {
  const laravel = { APP_NAME: "local", APP_ENV: "local", APP_DEBUG: "true", APP_URL: "http://localhost", LOG_LEVEL: "debug" };
  assert.deepEqual(forVisitors(laravel, "https://shop.example.com/"), { APP_ENV: "production", APP_DEBUG: "false", APP_URL: "https://shop.example.com" });
  // Without an address there is none to fill in.
  assert.deepEqual(forVisitors(laravel), { APP_ENV: "production", APP_DEBUG: "false" });
  assert.deepEqual(forVisitors({ APP_ENV: "production", APP_DEBUG: "false", APP_URL: "https://shop.example.com" }, "https://other.example.com"), {});
  // Each framework's own words, written as they are there.
  assert.deepEqual(forVisitors({ ASPNETCORE_ENVIRONMENT: "Development" }), { ASPNETCORE_ENVIRONMENT: "Production" });
  assert.deepEqual(forVisitors({ DEBUG: "True", DJANGO_DEBUG: "1" }), { DEBUG: "False", DJANGO_DEBUG: "0" });
  assert.deepEqual(forVisitors({ NODE_ENV: "dev", APP_ENV: "dev" }), { NODE_ENV: "production", APP_ENV: "prod" });
  // `DEBUG` of Node's debug package names what it prints.
  assert.deepEqual(forVisitors({ DEBUG: "app:*", NODE_ENV: "staging", FEATURE: "true" }), {});
  assert.deepEqual(forVisitors({ APP_URL: "http://shop.test:8000/x" }, "https://a.example"), { APP_URL: "https://a.example" });
  // A server at home is found by its own name; that is filled in once.
  assert.deepEqual(forVisitors({ APP_URL: "http://localhost" }, "http://nas.local:8080/app/shop/"), { APP_URL: "http://nas.local:8080/app/shop" });
  assert.deepEqual(forVisitors({ APP_URL: "http://nas.local:8080/app/shop" }, "http://nas.local:8080/app/shop/"), {});
  // RAST opened on the server itself: no address for anyone else.
  assert.deepEqual(forVisitors({ APP_URL: "http://localhost:8000" }, "http://127.0.0.1:8080/app/shop/"), {});
});

test("passwords, keys and tokens stay hidden, what pages carry does not", () => {
  for (const [name, value] of [
    ["DB_PASSWORD", "x"],
    ["APP_KEY", "base64:x"],
    ["AWS_ACCESS_KEY_ID", "AKIA"],
    ["MIDTRANS_SERVER_KEY", "x"],
    ["GITHUB_TOKEN", "x"],
    ["JWT_SECRET", "x"],
    ["SENTRY_DSN", "https://x"],
    ["DATABASE_URL", "mysql://shop:pw@localhost/shop"],
  ] as const)
    assert.equal(isSecret(name, value), true, name);
  for (const [name, value] of [
    ["APP_NAME", "Shop"],
    ["DB_PASSWORD", ""],
    ["DATABASE_URL", "sqlite:///data/app.db"],
    ["VITE_MAPS_KEY", "x"],
    ["NEXT_PUBLIC_API_KEY", "x"],
    ["KEYBOARD", "qwerty"],
    ["SESSION_DRIVER", "database"],
  ] as const)
    assert.equal(isSecret(name, value), false, name);
});

test("saving keeps what another page saved meanwhile", () => {
  const before = { A: "1", B: "2", C: "3" };
  // Here A was changed and C taken away; meanwhile elsewhere B changed and D came.
  assert.deepEqual(rebaseEnv(before, { A: "9", B: "2" }, { A: "1", B: "5", C: "3", D: "4" }), { A: "9", B: "5", D: "4" });
  assert.equal(sameEnv({ A: "1", B: "" }, { B: "", A: "1" }), true);
  assert.equal(sameEnv({ A: "1" }, { B: "1" }), false);
  assert.equal(sameEnv({ A: "1" }, { A: "1", B: "" }), false);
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
