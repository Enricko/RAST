// A web page window reads its app's program: whole, held once, and with its
// progress, whatever the announced size.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readAll } from "../src/core/web-window";

const parts = [new Uint8Array([1, 2, 3]), new Uint8Array([4]), new Uint8Array([5, 6, 7, 8])];

function response(): Response {
  return new Response(
    new ReadableStream({
      start(controller) {
        for (const part of parts) controller.enqueue(part);
        controller.close();
      },
    }),
  );
}

test("the bytes are whole and counted as they come", async () => {
  // The right size, one too small, one too large, and none.
  for (const size of [8, 3, 4096, 0]) {
    const seen: number[] = [];
    const bytes = await readAll(response(), size, (done) => seen.push(done));
    assert.deepEqual([...new Uint8Array(bytes)], [1, 2, 3, 4, 5, 6, 7, 8], `size ${size}`);
    assert.equal(bytes.byteLength, 8);
    assert.deepEqual(seen, [3, 4, 8]);
  }
});

test("without progress to show they are read as they are", async () => {
  assert.equal((await readAll(response(), 8, null)).byteLength, 8);
});
