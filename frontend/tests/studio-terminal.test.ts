import assert from "node:assert/strict";
import test from "node:test";

import { socketUrl } from "../src/apps/applications/terminal";
import { migrateCommand, terminalBlock } from "../src/apps/studio/terminal";

test("a web app's terminal is on the page's own host", () => {
  const path = "/api/studio/projects/3f2b8c1e/terminal";
  assert.equal(socketUrl({ protocol: "https:", host: "rast.example.com" }, path), "wss://rast.example.com/api/studio/projects/3f2b8c1e/terminal");
  assert.equal(socketUrl({ protocol: "http:", host: "192.168.1.20:8720" }, path), "ws://192.168.1.20:8720/api/studio/projects/3f2b8c1e/terminal");
});

test("the migration command is the framework's", () => {
  const of = (kind: string, command = "") => migrateCommand({ kind, command });
  assert.equal(of("Laravel"), "php artisan migrate --force");
  assert.equal(of("Laravel for Rust"), "./.rast-app migrate --force");
  assert.equal(of("Rails"), "RAILS_ENV=production bundle exec rails db:migrate");
  // Django runs with the Python of its .venv when it has one.
  assert.equal(of("Django", ".venv/bin/python manage.py runserver 0.0.0.0:$PORT --noreload"), ".venv/bin/python manage.py migrate");
  assert.equal(of("Django", "python3 manage.py runserver 0.0.0.0:$PORT --noreload"), "python3 manage.py migrate");
  assert.equal(of("Django", "gunicorn site.wsgi"), "python3 manage.py migrate");
  for (const kind of ["Node.js", "Static site", "Dockerfile", "Go", "PHP", ""]) assert.equal(of(kind), null, kind);
});

test("a terminal opens in a running app with a server", () => {
  const live = { mode: "server" } as never;
  const pages = { mode: "static" } as never;
  assert.equal(terminalBlock({ deployed: false, live: null, status: "new" }), "new");
  assert.equal(terminalBlock({ deployed: false, live: null, status: "deploying" }), "new");
  assert.equal(terminalBlock({ deployed: true, live: pages, status: "running" }), "pages");
  assert.equal(terminalBlock({ deployed: true, live, status: "stopped" }), "stopped");
  assert.equal(terminalBlock({ deployed: true, live, status: "down" }), "stopped");
  assert.equal(terminalBlock({ deployed: true, live, status: "running" }), null);
  // The live deployment runs while the next one is made.
  assert.equal(terminalBlock({ deployed: true, live, status: "deploying" }), null);
  assert.equal(terminalBlock({ deployed: true, live, status: "failed" }), null);
});
