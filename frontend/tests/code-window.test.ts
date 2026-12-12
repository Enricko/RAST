import assert from "node:assert/strict";
import test from "node:test";

import { attachCodeWindow, folderOfAddress } from "../src/core/code-window";

test("the folder VS Code shows is a place in the person's files", () => {
  const at = (query: string): string | null => folderOfAddress(`https://rast.test/code/${query}`);
  assert.equal(at("?folder=/home/alice"), "/");
  assert.equal(at("?folder=%2Fhome%2Falice%2Fmy%20site%2Fsrc"), "/my site/src");
  // Nothing open, a workspace file, or a folder outside the home folder.
  assert.equal(at(""), null);
  assert.equal(at("?workspace=/home/alice/a.code-workspace"), null);
  assert.equal(at("?folder=/tmp/x"), null);
  assert.equal(at("?folder=/home"), null);
  assert.equal(at("?folder=/home/alice/../bob"), null);
  // Not VS Code's page (yet).
  assert.equal(folderOfAddress("about:blank"), null);
  assert.equal(folderOfAddress(""), null);
  assert.equal(folderOfAddress("https://rast.test/?folder=/home/alice"), null);
  assert.equal(typeof attachCodeWindow, "function");
});
