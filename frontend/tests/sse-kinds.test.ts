// Regression: the client listened only for a fixed list of event names, and
// an EventSource hands a named event only to a listener for that name, so
// `mail.changed` and `system.update` never reached Mail or Control Panel.
import { test } from "node:test";
import assert from "node:assert/strict";

class FakeSource {
  static last: FakeSource | null = null;
  readonly names = new Map<string, (event: { data: string; lastEventId: string }) => void>();
  onmessage: unknown = null;
  constructor() {
    FakeSource.last = this;
  }
  addEventListener(name: string, listener: (event: { data: string; lastEventId: string }) => void): void {
    this.names.set(name, listener);
  }
  close(): void {}
  fire(name: string, data: unknown, id: number): void {
    this.names.get(name)?.({ data: JSON.stringify(data), lastEventId: String(id) });
  }
}

const g = globalThis as Record<string, unknown>;
g.window = { setTimeout: () => 0, clearTimeout: () => undefined, setInterval: () => 0, clearInterval: () => undefined, addEventListener: () => undefined, removeEventListener: () => undefined };
g.document = { visibilityState: "visible", addEventListener: () => undefined, removeEventListener: () => undefined };
Object.defineProperty(globalThis, "navigator", { value: { onLine: true }, configurable: true });
g.EventSource = FakeSource;

test("a kind outside the built-in list reaches its subscriber", async () => {
  const { EventStream } = await import("../src/core/sse");
  const stream = new EventStream();
  const seen: string[] = [];
  stream.on("mail.changed", (event) => seen.push(event.kind));
  const source = FakeSource.last;
  assert.ok(source, "subscribing connects");
  source.fire("hello", { seq: 1 }, 1);
  source.fire("mail.changed", { addressId: 1 }, 2);
  // Subscribing to a brand-new kind on an open connection listens at once.
  stream.on("craft.saved", (event) => seen.push(event.kind));
  source.fire("craft.saved", {}, 3);
  assert.deepEqual(seen, ["mail.changed", "craft.saved"]);
  stream.dispose();
});
