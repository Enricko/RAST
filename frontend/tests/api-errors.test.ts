import assert from "node:assert/strict";
import test from "node:test";

import { friendlyFileError, READ_ONLY_MESSAGE } from "../src/apps/files/types";
import { ApiError, responseError } from "../src/core/api";

test("a failed answer's own reason is read from its error object", async () => {
  const answer = new Response(JSON.stringify({ error: { code: "too_many", message: "too many tries, wait a moment" } }), {
    status: 429,
    headers: { "retry-after": "30" },
  });
  const error = await responseError(answer);
  assert.equal(error.message, "too many tries, wait a moment");
  assert.equal(error.code, "too_many");
  assert.equal(error.retryAfterSecs, 30);
  const page = await responseError(new Response("<html>Bad gateway</html>", { status: 502 }));
  assert.equal(page.message, "Request failed (502)");
});

test("file errors say what is wrong", () => {
  const forbidden = (message: string) => friendlyFileError(new ApiError(403, "forbidden", message));
  assert.equal(forbidden("write permission required"), READ_ONLY_MESSAGE);
  assert.match(forbidden("no access"), /access to this folder was changed/);
  const large = (message: string) => friendlyFileError(new ApiError(413, "payload_too_large", message));
  assert.match(large("storage quota exceeded"), /storage quota/);
  assert.equal(large("the archive expands beyond the size limit"), "the archive expands beyond the size limit");
});
