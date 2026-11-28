import assert from "node:assert/strict";
import test from "node:test";
import { fullDeployUrl, STUDIO_COMMANDS } from "../src/apps/studio/index";

test("Sandbox Studio formats /app/<slug> URLs and exposes AI control commands", () => {
  assert.equal(fullDeployUrl("https://desktop.lufria.tech/", "/app/portfolio/"), "https://desktop.lufria.tech/app/portfolio/");
  assert.equal(fullDeployUrl("https://desktop.lufria.tech", "app/demo/"), "https://desktop.lufria.tech/app/demo/");
  const ids = STUDIO_COMMANDS.map((c) => c.id);
  assert.ok(ids.includes("project.create"));
  assert.ok(ids.includes("project.start"));
  assert.ok(ids.includes("project.deploy"));
  assert.ok(ids.includes("project.package"));
});
