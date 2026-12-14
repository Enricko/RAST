import assert from "node:assert/strict";
import { test } from "node:test";

import { databaseChanges, databaseServerNote } from "../src/apps/studio/database.ts";
import type { MysqlServers } from "../src/apps/studio/model.ts";

const servers: MysqlServers = {
  account: { installed: true, version: "8.4.13", databases: ["web_shop"], error: null },
  server: { installed: true, name: "MySQL", version: "8.4.13.1", running: true, databases: ["shop"], error: null },
};

test("the next deployment's database differs by server or name", () => {
  const live = { server: "account" as const, name: "web_shop", user: "web_shop_0a1b2c" };
  const same = { server: "account" as const, name: "web_shop" };
  assert.equal(databaseChanges({ deployed: true, database: live, nextDatabase: same }), false);
  assert.equal(databaseChanges({ deployed: true, database: live, nextDatabase: { ...same, server: "server" } }), true);
  assert.equal(databaseChanges({ deployed: true, database: live, nextDatabase: { ...same, name: "shop" } }), true);
  assert.equal(databaseChanges({ deployed: true, database: live, nextDatabase: null }), true);
  assert.equal(databaseChanges({ deployed: true, database: null, nextDatabase: same }), true);
  assert.equal(databaseChanges({ deployed: true, database: null, nextDatabase: null }), false);
  // Nothing runs yet, so nothing changes.
  assert.equal(databaseChanges({ deployed: false, database: null, nextDatabase: same }), false);
});

test("each MySQL server says what it is, or what it needs", () => {
  assert.equal(databaseServerNote("server", servers), "MySQL 8.4.13.1, the one the whole server uses.");
  assert.match(databaseServerNote("account", servers), /^MySQL 8\.4\.13, for your account only/);
  const none: MysqlServers = {
    account: { ...servers.account, installed: false, version: null },
    server: { ...servers.server, installed: false, running: false, name: null, version: null },
  };
  assert.match(databaseServerNote("server", none), /App Center/);
  assert.match(databaseServerNote("account", none), /App Center/);
  assert.match(databaseServerNote("server", { ...servers, server: { ...servers.server, running: false } }), /^MySQL is stopped/);
  // What the root helper said comes first.
  assert.equal(databaseServerNote("server", { ...servers, server: { ...servers.server, error: "Turn Terminal on." } }), "Turn Terminal on.");
  assert.equal(databaseServerNote("server", null), "");
});
