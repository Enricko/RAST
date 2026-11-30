import assert from "node:assert/strict";
import test from "node:test";

import { isAppAllowed } from "../src/apps/registry";
import type { Permissions } from "../src/core/types";

test("Control Panel stays allowed for non-admin accounts even if permissions mark it denied", () => {
  const denied: Permissions = {
    apps: {
      controlpanel: { allowed: false, readOnly: false, label: "Control Panel", installed: true },
      files: { allowed: false, readOnly: false, label: "File Station", installed: true },
    },
    groups: [],
  };
  assert.equal(isAppAllowed("controlpanel", denied, false), true);
  assert.equal(isAppAllowed("files", denied, false), false);
  assert.equal(isAppAllowed("controlpanel", null, false), true);
});
