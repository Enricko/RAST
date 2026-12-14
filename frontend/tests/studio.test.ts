import assert from "node:assert/strict";
import test from "node:test";
import { canRollBack, formatEnv, fullDeployUrl, parseEnv, STUDIO_COMMANDS } from "../src/apps/studio/index";
import type { Release } from "../src/apps/studio/model";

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
  const release: Release = { number: 3, state: "ready", kind: "", mode: "static", command: "", publicDir: "", error: null, files: true, createdBy: "a", createdAt: 0, finishedAt: 1 };
  assert.equal(canRollBack(release, 4), true);
  assert.equal(canRollBack(release, 3), false);
  assert.equal(canRollBack({ ...release, files: false }, 4), false);
  assert.equal(canRollBack({ ...release, state: "failed" }, 4), false);
});
