import assert from "node:assert/strict";
import test from "node:test";
import { backgroundHandoverTimeoutMs } from "../context.ts";
import { reason } from "../failure.ts";

test("compaction deadlines and non-shrinking summaries retain specific failure classes", () => {
  for (const text of ["交接说明超过 45 秒未输出首个有效正文", "交接说明超过 30 秒无有效输出", "交接说明超过总时限（90 秒）"]) {
    assert.equal(reason(new Error(text)), "model_timeout");
  }
  assert.equal(reason(new Error("摘要未缩小")), "summary_too_long");
  assert.equal(reason(new Error("unclassified upstream error")), "model_unavailable");
});

test("only a timed-out background retry may keep making progress past 90 seconds", () => {
  assert.equal(backgroundHandoverTimeoutMs(), 90_000);
  assert.equal(backgroundHandoverTimeoutMs(0, "model_timeout"), 90_000);
  assert.equal(backgroundHandoverTimeoutMs(2, "connection_reset"), 90_000);
  assert.equal(backgroundHandoverTimeoutMs(1, "model_timeout"), 600_000);
  assert.equal(backgroundHandoverTimeoutMs(3, "model_timeout"), 600_000);
});
