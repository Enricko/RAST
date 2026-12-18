import assert from "node:assert/strict";
import test from "node:test";

import { WebBridge, type WebNotification } from "../src/core/web-bridge";

test("WebBridge relays <app>:notify / rastNotify messages safely to host", () => {
  const received: WebNotification[] = [];
  const bridge = new WebBridge(
    { postMessage() {} },
    { notify: (item) => received.push(item) },
  );

  bridge.receive({
    rastWeb: 1,
    kind: "notify",
    title: "Note saved",
    body: "Stored in /Documents/todo.md",
    level: "success",
    persist: true,
    actionParams: { path: "/Documents/todo.md" },
  });

  bridge.receive({ rastWeb: 1, kind: "notify", title: "   " });
  bridge.receive({ rastWeb: 1, kind: "notify", title: "Heads up", level: "loud", persist: false });

  assert.equal(received.length, 2);
  assert.deepEqual(received[0], {
    title: "Note saved",
    body: "Stored in /Documents/todo.md",
    kind: "success",
    persist: true,
    actionParams: { path: "/Documents/todo.md" },
  });
  assert.deepEqual(received[1], {
    title: "Heads up",
    body: "",
    kind: "info",
    persist: false,
  });
});

test("ToastCenter keeps normal toasts ephemeral unless persist is explicitly true", async () => {
  const { shouldPersistToast } = await import("../src/core/toast");
  assert.equal(shouldPersistToast(), false);
  assert.equal(shouldPersistToast({}), false);
  assert.equal(shouldPersistToast({ persist: false }), false);
  assert.equal(shouldPersistToast({ persist: true }), true);
});
