import assert from "node:assert/strict";
import test from "node:test";

import {
  catalogCategories,
  filterCatalog,
  generatePassword,
  initialValues,
  installErrors,
  installedProjects,
  openUrl,
  visibleFields,
  type CatalogTemplate,
} from "../src/apps/applications/catalog";
import type { EngineContainer } from "../src/apps/applications/model";

function template(extra: Partial<CatalogTemplate> = {}): CatalogTemplate {
  return {
    id: "nextcloud",
    name: "Nextcloud",
    category: "Files & sync",
    summary: "Your own cloud.",
    description: "Files, calendars and contacts.",
    website: "https://nextcloud.com",
    color: "#0082c9",
    monogram: "Nc",
    images: ["nextcloud:35-apache", "mariadb:11.8"],
    notes: [],
    open: { port: "HTTP_PORT", path: "/" },
    fields: [
      { key: "HTTP_PORT", label: "Web port", kind: "port", default: "8080" },
      { key: "ADMIN_USER", label: "Admin user name", kind: "username", default: "admin" },
      { key: "ADMIN_PASSWORD", label: "Admin password", kind: "password" },
      { key: "TRUSTED_DOMAINS", label: "Server address", kind: "hosts", prefill: "hostname" },
      { key: "DB_PASSWORD", label: "Database password", kind: "secret" },
    ],
    compose: "services: {}",
    ...extra,
  };
}

function container(image: string, project: string, hostPort?: number): EngineContainer {
  return {
    id: `${project}-${image}`,
    name: project,
    image,
    state: "running",
    status: "Up",
    ports: hostPort ? [{ hostPort, containerPort: 80, protocol: "tcp" }] : [],
    mounts: [],
    labels: {},
    project,
    service: "app",
    managed: true,
    slug: project,
  };
}

test("generated secrets are not form fields", () => {
  assert.deepEqual(
    visibleFields(template()).map((f) => f.key),
    ["HTTP_PORT", "ADMIN_USER", "ADMIN_PASSWORD", "TRUSTED_DOMAINS"],
  );
});

test("search and categories", () => {
  const list = [template(), template({ id: "jellyfin", name: "Jellyfin", category: "Media", summary: "Stream your films." })];
  assert.deepEqual(catalogCategories(list), ["Files & sync", "Media"]);
  assert.deepEqual(filterCatalog(list, "", "Media").map((t) => t.id), ["jellyfin"]);
  assert.deepEqual(filterCatalog(list, "stream films", "").map((t) => t.id), ["jellyfin"]);
  assert.deepEqual(filterCatalog(list, "CLOUD", "").map((t) => t.id), ["nextcloud"]);
  assert.deepEqual(filterCatalog(list, "cloud", "Media"), []);
});

test("initial values pick free ports and fill the form", () => {
  const used = new Set(["8080/tcp", "8081/tcp"]);
  const values = initialValues(template(), { hostname: "nas.local", timezone: "Asia/Jakarta", used, password: () => "secret-pass" });
  assert.equal(values.HTTP_PORT, "8082");
  assert.equal(values.ADMIN_USER, "admin");
  assert.equal(values.ADMIN_PASSWORD, "secret-pass");
  assert.equal(values.TRUSTED_DOMAINS, "nas.local");
  assert.equal(values.DB_PASSWORD, undefined);
  // The set passed in is not changed.
  assert.equal(used.size, 2);
});

test("two port fields never get the same port", () => {
  const t = template({
    fields: [
      { key: "A", label: "A", kind: "port", default: "3000" },
      { key: "B", label: "B", kind: "port", default: "3000" },
      { key: "TZ", label: "Time zone", kind: "timezone", prefill: "timezone", default: "UTC" },
    ],
  });
  const values = initialValues(t, { hostname: "", timezone: "bad zone!", used: new Set() });
  assert.equal(values.A, "3000");
  assert.equal(values.B, "3001");
  assert.equal(values.TZ, "UTC");
});

test("install errors mirror the server's checks", () => {
  const ok = { HTTP_PORT: "8090", ADMIN_USER: "admin", ADMIN_PASSWORD: "long enough", TRUSTED_DOMAINS: "nas.local 10.0.0.2" };
  const used = new Set(["8080/tcp"]);
  assert.deepEqual(installErrors(template(), ok, used), []);
  const keys = (values: Record<string, string>) => installErrors(template(), { ...ok, ...values }, used).map((e) => e.key);
  assert.deepEqual(keys({ HTTP_PORT: "8080" }), ["HTTP_PORT"]);
  assert.deepEqual(keys({ HTTP_PORT: "0" }), ["HTTP_PORT"]);
  assert.deepEqual(keys({ HTTP_PORT: "80.5" }), ["HTTP_PORT"]);
  assert.deepEqual(keys({ ADMIN_USER: "bad name" }), ["ADMIN_USER"]);
  assert.deepEqual(keys({ ADMIN_PASSWORD: "short" }), ["ADMIN_PASSWORD"]);
  assert.deepEqual(keys({ TRUSTED_DOMAINS: "" }), ["TRUSTED_DOMAINS"]);
  assert.deepEqual(keys({ TRUSTED_DOMAINS: "nas/evil" }), ["TRUSTED_DOMAINS"]);
  // Passwords keep spaces; they are not trimmed.
  assert.deepEqual(keys({ ADMIN_PASSWORD: "  spaced  " }), []);
});

test("generated passwords are long and unambiguous", () => {
  const password = generatePassword();
  assert.equal(password.length, 20);
  assert.match(password, /^[a-km-zA-HJ-NP-Z2-9]+$/);
  assert.notEqual(generatePassword(), password);
  // Bytes past the rejection limit are skipped, not folded onto the alphabet.
  let calls = 0;
  const biased = generatePassword(4, (bytes) => {
    calls += 1;
    bytes.fill(calls === 1 ? 255 : 0);
    return bytes;
  });
  assert.equal(biased, "aaaa");
});

test("open link uses the app's port", () => {
  assert.equal(openUrl(template(), { HTTP_PORT: "8090" }, { protocol: "https:", hostname: "nas.local" }), "http://nas.local:8090/");
  assert.equal(openUrl(template(), { HTTP_PORT: "8090" }, { protocol: "http:", hostname: "fd00::1" }), "http://[fd00::1]:8090/");
  assert.equal(openUrl(template(), { HTTP_PORT: "8090" }, { protocol: "https:", hostname: "rast.example.com" }, true), "http://localhost:8090/");
  assert.equal(openUrl(template({ open: undefined }), { HTTP_PORT: "8090" }, { protocol: "http:", hostname: "nas" }), null);
});

test("installed apps are found by their main image", () => {
  const containers = [container("nextcloud:35-apache", "rast-cloud"), container("mariadb:11.8", "rast-cloud"), container("nginx", "web")];
  assert.deepEqual(installedProjects(template(), containers), ["rast-cloud"]);
  assert.deepEqual(installedProjects(template({ images: ["jellyfin/jellyfin:12"] }), containers), []);
});

test("single host fields prefill hostname and reject spaces", () => {
  const t = template({
    fields: [
      { key: "HTTP_PORT", label: "Web port", kind: "port", default: "5678" },
      { key: "SITE_HOST", label: "Server address", kind: "host", prefill: "hostname", default: "localhost" },
    ],
  });
  assert.equal(initialValues(t, { hostname: "nas.local", timezone: "UTC", used: new Set() }).SITE_HOST, "nas.local");
  assert.equal(initialValues(t, { hostname: "", timezone: "UTC", used: new Set() }).SITE_HOST, "localhost");
  assert.deepEqual(installErrors(t, { HTTP_PORT: "5678", SITE_HOST: "nas.local" }, new Set()), []);
  assert.deepEqual(installErrors(t, { HTTP_PORT: "5678", SITE_HOST: "nas.local 10.0.0.2" }, new Set()).map((e) => e.key), ["SITE_HOST"]);
  assert.deepEqual(installErrors(t, { HTTP_PORT: "5678", SITE_HOST: "nas/evil" }, new Set()).map((e) => e.key), ["SITE_HOST"]);
  assert.deepEqual(installErrors(t, { HTTP_PORT: "5678", SITE_HOST: "" }, new Set()).map((e) => e.key), ["SITE_HOST"]);
});
