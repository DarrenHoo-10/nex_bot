import assert from "node:assert/strict";
import test from "node:test";
import { backgroundHandoverTimeoutMs } from "../context.ts";

test("only a timed-out background retry may keep making progress past 90 seconds", () => {
  assert.equal(backgroundHandoverTimeoutMs(), 90_000);
  assert.equal(backgroundHandoverTimeoutMs(0, "model_timeout"), 90_000);
  assert.equal(backgroundHandoverTimeoutMs(2, "connection_reset"), 90_000);
  assert.equal(backgroundHandoverTimeoutMs(1, "model_timeout"), 600_000);
  assert.equal(backgroundHandoverTimeoutMs(3, "model_timeout"), 600_000);
});
