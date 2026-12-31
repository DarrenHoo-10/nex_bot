import assert from "node:assert/strict";
import test from "node:test";
import { convertToLlm, type FileEntry } from "@earendil-works/pi-coding-agent";
import { Bridge } from "../bridge.ts";
import { Pipe, type CacheTelemetry, type Snapshot, type Start, type SummarySegment } from "../protocol.ts";
import {
  CACHE_COLD_IDLE_MS,
  HANDOVER_BATCH_INPUT_MAX,
  HANDOVER_BATCH_INPUT_MIN,
  HANDOVER_BATCH_OUTPUT_MAX,
  HANDOVER_BATCH_OUTPUT_MIN,
  HANDOVER_EMERGENCY_TIMEOUT_MS,
  HANDOVER_RETAINED_TURNS,
  MAX_STABLE_SEGMENTS,
  STABLE_SEGMENT_DELIMITER,
  type ContextMessage,
  appendStableSegment,
  applyRequestPrompt,
  classifyRawStreamChunk,
  collectAllowedHandoverCitationIds,
  compactionBatchBudget,
  computeCompactionPayloadBudget,
  decideCompactionActivation,
  extractActiveStableSegments,
  extractPreparedStableSegments,
  fitCompactionPrefixToBudget,
  handoverReasoning,
  isValidBodyTextDelta,
  isWarmCacheWithHeadroom,
  localContext,
  prepareCompactionMessages,
  reductionLimits,
  renderStableSegments,
  safeKeepCut,
  selectIncrementalCompactionBatch,
  tokens,
  validateHandoverSummary,
  validateSegmentChainCoverage,
} from "../context.ts";

function userEntry(id: string, parentId: string | null, text: string, inputId?: string): FileEntry {
  return {
    type: "custom_message",
    id,
    parentId,
    timestamp: "2026-12-31T00:00:00.000Z",
    customType: "nex.input",
    content: [{ type: "text", text }],
    display: false,
    details: { inputId: inputId ?? id, seq: 1, hash: "h" },
  };
}

function assistantEntry(id: string, parentId: string | null, text: string, toolCallId?: string): FileEntry {
  const content: Array<Record<string, unknown>> = [{ type: "text", text }];
  if (toolCallId) {
    content.push({ type: "toolCall", id: toolCallId, name: "memory.search", arguments: { query: "q" } });
  }
  return {
    type: "message",
    id,
    parentId,
    timestamp: "2026-12-31T00:00:01.000Z",
    message: {
      role: "assistant",
      timestamp: 1,
      content,
      api: "anthropic-messages",
      provider: "nex",
      model: "claude",
      stopReason: toolCallId ? "toolUse" : "stop",
      usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } },
    },
  } as unknown as FileEntry;
}

function toolResultEntry(
  id: string,
  parentId: string | null,
  toolCallId: string,
  text: string,
): Extract<FileEntry, { type: "message" }> {
  return {
    type: "message",
    id,
    parentId,
    timestamp: "2026-12-31T00:00:02.000Z",
    message: {
      role: "toolResult",
      timestamp: 2,
      toolCallId,
      toolName: "memory.search",
      content: [{ type: "text", text }],
      isError: false,
    },
  } as unknown as Extract<FileEntry, { type: "message" }>;
}

function buildProjection(entries: readonly FileEntry[]): Map<string, ContextMessage[]> {
  const map = new Map<string, ContextMessage[]>();
  for (const entry of entries) {
    if (entry.type === "custom_message") {
      map.set(entry.id, [{ role: "user", content: entry.content }]);
    } else if (entry.type === "message") {
      map.set(entry.id, [entry.message as unknown as ContextMessage]);
    } else if (entry.type === "compaction") {
      map.set(entry.id, [{ role: "compactionSummary", content: entry.summary }]);
    }
  }
  return map;
}

test("handoverReasoning preserves Anthropic cache compatibility and lowers non-Anthropic / emergency", () => {
  assert.equal(handoverReasoning("anthropic", "off", true, false), undefined);
  assert.equal(handoverReasoning("anthropic", undefined, false, false), undefined);
  // Anthropic preserves session thinking level during normal/background compaction to keep prompt cache warm.
  assert.equal(handoverReasoning("anthropic", "high", true, false), "high");
  assert.equal(handoverReasoning("anthropic", "xhigh", false, false), "xhigh");
  // Emergency 15s foreground compaction lowers Anthropic to low.
  assert.equal(handoverReasoning("anthropic", "high", false, true), "low");
  // Non-Anthropic providers lower to low safely without busting prefix cache.
  assert.equal(handoverReasoning("openai", "high", true, false), "low");
  assert.equal(handoverReasoning("openai", "medium", false, false), "low");
});

test("isValidBodyTextDelta distinguishes first valid text from empty heartbeats and whitespace", () => {
  assert.equal(isValidBodyTextDelta(""), false);
  assert.equal(isValidBodyTextDelta("   \n\t\r "), false);
  assert.equal(isValidBodyTextDelta(null), false);
  assert.equal(isValidBodyTextDelta(undefined), false);
  assert.equal(isValidBodyTextDelta("你好"), true);
  assert.equal(isValidBodyTextDelta("  ## 标题"), true);
});

test("compactionBatchBudget targets 24k-32k input / 2k-4k output, shrinks after failure, and caps emergency", () => {
  const normal = compactionBatchBudget({ contextWindow: 200_000, maxOutputTokens: 16_000, failureAttempts: 0 });
  assert.ok(normal.inputTarget >= HANDOVER_BATCH_INPUT_MIN && normal.inputTarget <= HANDOVER_BATCH_INPUT_MAX);
  assert.ok(normal.inputMax <= HANDOVER_BATCH_INPUT_MAX);
  assert.ok(normal.outputMax >= HANDOVER_BATCH_OUTPUT_MIN && normal.outputMax <= HANDOVER_BATCH_OUTPUT_MAX);
  assert.equal(normal.scalePct, 100);

  const after1 = compactionBatchBudget({ contextWindow: 200_000, maxOutputTokens: 16_000, failureAttempts: 1 });
  const after2 = compactionBatchBudget({ contextWindow: 200_000, maxOutputTokens: 16_000, failureAttempts: 2 });
  assert.equal(after1.scalePct, 75);
  assert.equal(after2.scalePct, 50);
  assert.ok(after1.inputTarget < normal.inputTarget);
  assert.ok(after2.inputTarget < after1.inputTarget);

  const emergency = compactionBatchBudget({ contextWindow: 200_000, maxOutputTokens: 16_000, emergency: true });
  assert.ok(emergency.inputMax <= 24_000);
  assert.equal(emergency.outputMax, HANDOVER_BATCH_OUTPUT_MIN);
  assert.equal(HANDOVER_EMERGENCY_TIMEOUT_MS, 15_000);

  // Small model capability adjustment.
  const small = compactionBatchBudget({ contextWindow: 32_000, maxOutputTokens: 2_000 });
  assert.ok(small.inputMax < 16_000);
  assert.ok(small.outputMax <= 2_000);
});

test("safeKeepCut never drops uncovered tail entries and never splits paired toolCall/toolResult", () => {
  const entries: FileEntry[] = [
    userEntry("u1", null, "turn 1"),
    assistantEntry("a1", "u1", "calling tool", "call-1"),
    toolResultEntry("tr1", "a1", "call-1", "tool output"),
    assistantEntry("a2", "tr1", "done turn 1"),
    userEntry("u2", "a2", "turn 2 uncovered"),
    assistantEntry("a3", "u2", "reply 2"),
  ];
  const proj = buildProjection(entries);

  // Covered only through a2, even if caller requests keepIndex past u2, safeKeepCut pins to u2 (index 4).
  assert.equal(safeKeepCut(entries, "a2", 5, proj), 4);

  // Covered through a1 (contains toolCall call-1); tr1 is at index 2 so keepIndex must back up to a1 (index 1)
  // rather than leaving an orphaned toolResult at index 2.
  assert.equal(safeKeepCut(entries, "a1", 2, proj), 1);

  // Unknown covered entry returns -1 so invalid cut is never applied.
  assert.equal(safeKeepCut(entries, "missing-entry", 2, proj), -1);
});

test("selectIncrementalCompactionBatch picks earliest uncovered complete turns, respects retained turns and topic boundary", () => {
  const entries: FileEntry[] = [
    userEntry("u1", null, "第一轮".repeat(200)),
    assistantEntry("a1", "u1", "第一轮回复".repeat(200)),
    userEntry("u2", "a1", "第二轮".repeat(200)),
    assistantEntry("a2", "u2", "第二轮回复".repeat(200)),
    userEntry("u3", "a2", "显式切话题新输入"),
    assistantEntry("a3", "u3", "新话题回复"),
    userEntry("u4", "a3", "最近一轮"),
    assistantEntry("a4", "u4", "最近回复"),
  ];
  const proj = buildProjection(entries);
  const budget = compactionBatchBudget({ contextWindow: 200_000, maxOutputTokens: 8_000 });

  // With explicit topic boundary at u3 and retainTurns=0, folds strictly before u3 without crossing boundary.
  const topicBatch = selectIncrementalCompactionBatch(entries, proj, {
    budget,
    maintain: true,
    explicitTopicBoundaryEntry: "u3",
    retainTurns: 0,
  });
  assert.ok(topicBatch);
  assert.equal(topicBatch.firstEntry, "u1");
  assert.equal(topicBatch.lastEntry, "a2");
  assert.equal(topicBatch.keepIndex, 4);

  // Rolling incremental preparation: when u1..a1 is already prepared, starts cleanly at u2 and preserves prior body.
  const rolling = selectIncrementalCompactionBatch(entries, proj, {
    budget,
    maintain: true,
    preparedFirstEntry: "u1",
    preparedLastEntry: "a1",
    preparedBody: "## 标题\n- 第一轮摘要 entry:u1",
    retainTurns: HANDOVER_RETAINED_TURNS,
  });
  assert.ok(rolling);
  assert.equal(rolling.firstEntry, "u1");
  assert.equal(rolling.coveredEntries[0].id, "u2");
  assert.equal(rolling.lastEntry, "a2");
  assert.equal(rolling.priorHandoverBody, "## 标题\n- 第一轮摘要 entry:u1");
  assert.ok(rolling.spanOriginalTokens >= rolling.rawCoveredTokens);

  // When prepared handover already covers ALL compactable turns (prepIdx + 1 >= eligibleEnd),
  // MUST skip cleanly (return undefined) and NEVER fall back to batchStart = 0 to re-compact the same range.
  const alreadyCovered = selectIncrementalCompactionBatch(entries, proj, {
    budget,
    maintain: true,
    preparedFirstEntry: "u1",
    preparedLastEntry: "a2",
    preparedBody: "## 标题\n- 已覆盖全部旧轮次 entry:u1 entry:a2",
    retainTurns: 2,
  });
  assert.equal(alreadyCovered, undefined);

  // Never repeatedly re-compacts only a prior compaction entry with no substantive uncovered turns.
  const summaryOnly: FileEntry[] = [
    {
      type: "compaction",
      id: "cmp1",
      parentId: null,
      timestamp: "2026-12-31T00:00:00.000Z",
      summary: "## 标题\n- 旧摘要",
      firstKeptEntryId: "u4",
      tokensBefore: 1000,
    },
    userEntry("u4", "cmp1", "最近一轮"),
    assistantEntry("a4", "u4", "最近回复"),
  ];
  assert.equal(
    selectIncrementalCompactionBatch(summaryOnly, buildProjection(summaryOnly), {
      budget,
      maintain: true,
      retainTurns: 1,
    }),
    undefined,
  );
});

test("fitCompactionPrefixToBudget strictly enforces batch input cap on oversized 180k tool output and keeps raw prefix only when within cap", () => {
  const limits = reductionLimits({ contextWindow: 200_000, maxOutputTokens: 8_192, calibration: 1 });
  const shrunkBudget = compactionBatchBudget({
    contextWindow: 200_000,
    maxOutputTokens: 8_192,
    batchScalePct: 75,
    emergency: false,
  });
  const payloadBudget = computeCompactionPayloadBudget({
    contextWindow: 200_000,
    maxOutputTokens: 8_192,
    limits,
    batchBudget: shrunkBudget,
    fixedOverheadTokens: 3_000,
    instructionTokens: 800,
  });

  // 1) Small raw prefix fits inside batch cap -> preserves raw unmodified prefix for prompt-cache reuse.
  const smallEntries = [userEntry("u-sm", null, "短问题"), assistantEntry("a-sm", "u-sm", "短回答")];
  const smallProj = buildProjection(smallEntries);
  const smallItems = smallEntries.map((sourceEntry) => ({
    sourceEntry,
    messages: smallProj.get(sourceEntry.id) ?? [],
  }));
  const smallFit = fitCompactionPrefixToBudget({
    coveredItems: smallItems,
    payloadBudget,
    limits,
    contextWindow: 200_000,
  });
  assert.equal(smallFit.usedRawPrefix, true);
  assert.equal(smallFit.fitsBatch, true);
  assert.ok(smallFit.historyTokens <= payloadBudget.historyMaxTokens);

  // 2) Giant first turn (~180k-token tool output) on a 200k window MUST NOT bypass batch inputMax:
  //    falls back to restorable entry:<id> folding so historyTokens <= historyMaxTokens.
  const hugeTool = toolResultEntry("tr-180k", "a-1", "call-1", "huge-output-line-".repeat(40_000));
  const hugeEntries: FileEntry[] = [
    userEntry("u-1", null, "分析超大输出"),
    assistantEntry("a-1", "u-1", "调用工具", "call-1"),
    hugeTool,
  ];
  const hugeProj = buildProjection(hugeEntries);
  const hugeItems = hugeEntries.map((sourceEntry) => ({
    sourceEntry,
    messages: hugeProj.get(sourceEntry.id) ?? [],
  }));
  const hugeFit = fitCompactionPrefixToBudget({
    coveredItems: hugeItems,
    payloadBudget,
    limits,
    contextWindow: 200_000,
  });
  assert.equal(hugeFit.usedRawPrefix, false, "must not send 180k raw tool output past batch cap");
  assert.equal(hugeFit.fitsBatch, true);
  assert.ok(hugeFit.historyTokens <= payloadBudget.historyMaxTokens);
  assert.ok(JSON.stringify(hugeFit.messages).includes("entry:tr-180k"), "must preserve restorable citation");

  // 3) Emergency compaction on a massive single non-tool message is ALSO strictly capped.
  const emergencyBudget = compactionBatchBudget({
    contextWindow: 200_000,
    maxOutputTokens: 8_192,
    emergency: true,
  });
  const emergencyPayload = computeCompactionPayloadBudget({
    contextWindow: 200_000,
    maxOutputTokens: 8_192,
    limits,
    batchBudget: emergencyBudget,
    fixedOverheadTokens: 3_000,
    instructionTokens: 800,
  });
  const giantTextEntry = userEntry("u-giant", null, "大段原文内容 ".repeat(35_000));
  const giantProj = buildProjection([giantTextEntry]);
  const emergencyFit = fitCompactionPrefixToBudget({
    coveredItems: [{ sourceEntry: giantTextEntry, messages: giantProj.get("u-giant") ?? [] }],
    payloadBudget: emergencyPayload,
    limits,
    contextWindow: 200_000,
  });
  assert.equal(emergencyFit.usedRawPrefix, false);
  assert.ok(emergencyFit.historyTokens <= emergencyPayload.historyMaxTokens);
  assert.ok(JSON.stringify(emergencyFit.messages).includes("entry:u-giant"));
});

test("validateHandoverSummary & collectAllowedHandoverCitationIds enforce real citations, block tail/fake refs, and align merged savings", () => {
  const branch: FileEntry[] = [
    userEntry("u0", null, "更早边界"),
    userEntry("u1", "u0", "覆盖轮 1"),
    assistantEntry("a1", "u1", "覆盖回复 1"),
    userEntry("u-tail", "a1", "未覆盖尾部"),
    assistantEntry("a-tail", "u-tail", "未覆盖尾部回复"),
  ];
  const covered = new Set(["u1", "a1"]);
  const allowedPrior = collectAllowedHandoverCitationIds({
    branch,
    coveredIds: covered,
    lastEntryId: "a1",
    priorHandoverBody: "## 旧摘要\n- 早期约束 entry:u0",
    anchorFirstId: "anchor-old",
  });
  // Allows real historical boundaries <= lastEntry + anchor; strictly excludes uncovered tail.
  assert.equal(allowedPrior.has("u0"), true);
  assert.equal(allowedPrior.has("anchor-old"), true);
  assert.equal(allowedPrior.has("u-tail"), false);
  assert.equal(allowedPrior.has("a-tail"), false);

  const ok = validateHandoverSummary({
    text: "## 标题\n- 保留约束 entry:u1\n- 沿用基线 entry:u0",
    coveredIds: covered,
    allowedPriorIds: allowedPrior,
    originalTokens: 4_000,
  });
  assert.equal(ok.valid, true);
  assert.ok(ok.savedTokens > 3_500);
  assert.equal(ok.validCitations, 2);

  // Rejects summaries with ZERO entry:<id> citations when covering entries.
  const missingCitation = validateHandoverSummary({
    text: "## 标题\n- 没有任何原文引用的一段摘要",
    coveredIds: covered,
    allowedPriorIds: allowedPrior,
    originalTokens: 4_000,
  });
  assert.equal(missingCitation.valid, false);
  assert.equal(missingCitation.validCitations, 0);

  // Rejects citations pointing into the uncovered tail.
  const tailCitation = validateHandoverSummary({
    text: "## 标题\n- 引用了未覆盖尾部 entry:u-tail",
    coveredIds: covered,
    allowedPriorIds: allowedPrior,
    originalTokens: 4_000,
  });
  assert.equal(tailCitation.valid, false);
  assert.deepEqual(tailCitation.invalidCitations, ["u-tail"]);

  // Rejects fabricated / unknown entry citations.
  const badCitation = validateHandoverSummary({
    text: "## 标题\n- 编造出处 entry:nonexistent_999",
    coveredIds: covered,
    allowedPriorIds: allowedPrior,
    originalTokens: 4_000,
  });
  assert.equal(badCitation.valid, false);
  assert.deepEqual(badCitation.invalidCitations, ["nonexistent_999"]);

  // Incremental merge parity (prior summary + small delta): passes against both spanOriginalTokens
  // and (priorSummaryTokens + deltaOriginalTokens) so TS and Rust compact.rs agree.
  const mergedOk = validateHandoverSummary({
    text: "## 标题\n- 合并后精简结论 entry:u1 entry:u0\n" + "- 细节 ".repeat(200),
    coveredIds: covered,
    allowedPriorIds: allowedPrior,
    originalTokens: 1_500,
    spanOriginalTokens: 51_500,
    priorSummaryTokens: 2_500,
  });
  assert.equal(mergedOk.valid, true);
  assert.ok(mergedOk.summaryTokens < 51_500);
  assert.ok(mergedOk.summaryTokens < 4_000);

  // Rejects summaries that do not actually save space.
  const noSaving = validateHandoverSummary({
    text: "## 标题\n" + "- 很长的重复文本 entry:u1".repeat(500),
    coveredIds: covered,
    originalTokens: 200,
  });
  assert.equal(noSaving.valid, false);

  // Rejects missing headings.
  const noHeading = validateHandoverSummary({
    text: "没有标题的一段文字 entry:u1",
    coveredIds: covered,
    originalTokens: 4_000,
  });
  assert.equal(noHeading.valid, false);
});

test("classifyRawStreamChunk separates genuine empty keep-alives from thinking/metadata/text frames", () => {
  assert.equal(classifyRawStreamChunk(": keep-alive\n\n"), "empty_heartbeat");
  assert.equal(classifyRawStreamChunk("   \n"), "empty_heartbeat");
  assert.equal(classifyRawStreamChunk("event: ping\ndata: {\"type\":\"ping\"}\n\n"), "empty_heartbeat");
  assert.equal(
    classifyRawStreamChunk("data: {\"choices\":[{\"delta\":{}}]}\n\n"),
    "empty_heartbeat",
  );
  // Normal thinking deltas, metadata frames, and tool calls MUST NOT be misclassified as empty heartbeats.
  assert.equal(
    classifyRawStreamChunk("data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"先核对约束\"}}\n\n"),
    "non_body_event",
  );
  assert.equal(
    classifyRawStreamChunk("data: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\"}}\n\n"),
    "non_body_event",
  );
  assert.equal(
    classifyRawStreamChunk("data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"推理中\"}}]}\n\n"),
    "non_body_event",
  );
  assert.equal(
    classifyRawStreamChunk("data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"## 标题\"}}\n\n"),
    "body_or_data",
  );
});

test("prepareCompactionMessages shrinks bulky tool output while keeping entry citation", () => {
  const bulky = "log-line-".repeat(2_000);
  const items = [
    {
      sourceEntry: toolResultEntry("tr-big", "a1", "call-1", bulky),
      messages: [toolResultEntry("tr-big", "a1", "call-1", bulky).message as unknown as ContextMessage],
    },
  ];
  const prepared = prepareCompactionMessages(items);
  assert.equal(prepared.length, 1);
  const serialized = JSON.stringify(prepared[0].content);
  assert.ok(serialized.includes("entry:tr-big"));
  assert.ok(serialized.length < bulky.length / 4);
});

test("localContext folds older turns before touching the most recent retained complete turns", () => {
  const entries = [
    userEntry("u1", null, "older turn 1"),
    assistantEntry("a1", "u1", "older reply 1 ".repeat(300)),
    userEntry("u2", "a1", "recent turn 2"),
    assistantEntry("a2", "u2", "recent reply 2 ".repeat(100)),
    userEntry("u3", "a2", "recent turn 3"),
    assistantEntry("a3", "u3", "recent reply 3 ".repeat(100)),
    userEntry("u4", "a3", "current user turn"),
  ];
  const items = entries.map((sourceEntry) => ({
    sourceEntry,
    messages: buildProjection([sourceEntry]).get(sourceEntry.id) ?? [],
  }));
  // Free only enough tokens that folding turn 1 suffices; recent turns 2 and 3 must stay intact.
  const result = localContext(items as never, 6, 400);
  const joined = JSON.stringify(result);
  assert.ok(joined.includes("entry:a1"), "older turn 1 folded with entry ref");
  assert.ok(joined.includes("recent reply 2"), "recent turn 2 preserved");
  assert.ok(joined.includes("recent reply 3"), "recent turn 3 preserved");
  assert.ok(joined.includes("current user turn"), "current input preserved");
});

// ============================================================================
// Pillar 1: Stable Segmented Summaries (APEC-style) & Wire Request Prefix Parity
// ============================================================================

function serializeModelRequest(provider: "anthropic" | "openai", segments: readonly SummarySegment[], tailUserText: string): string {
  const llmMessages = convertToLlm([
    {
      role: "compactionSummary",
      summary: renderStableSegments(segments),
      tokensBefore: 64_000,
      timestamp: 1_700_000_000_000,
    },
    {
      role: "user",
      content: [{ type: "text", text: tailUserText }],
      timestamp: 1_700_000_001_000,
    },
  ] as never);
  const payload: {
    system?: string | Array<{ type: string; text?: string; cache_control?: unknown }>;
    tools?: Array<{ name: string }>;
    messages: Array<{ role: string; content: unknown }>;
  } = {
    ...(provider === "anthropic" ? { system: "stable-system-prompt" } : {}),
    tools: [{ name: "broker" }, { name: "computer_use" }],
    messages: provider === "openai"
      ? [{ role: "system", content: "stable-system-prompt" }, ...(llmMessages as Array<{ role: string; content: unknown }>)]
      : (llmMessages as Array<{ role: string; content: unknown }>),
  };
  applyRequestPrompt(provider, payload, {
    systemPrompt: "stable-system-prompt",
    volatilePrompt: "dynamic-constraints-and-state",
  });
  return JSON.stringify(payload);
}

test("APEC stable segments preserve byte-for-byte outgoing model request prefix across S1 -> S2 -> S3 and Bridge restart", async () => {
  const s1Body = "## 阶段 1\n- 已确立架构基线（出处：entry:u1）\n- 未决：确认索引策略（entry:a1）";
  const s2Body = "## 阶段 2\n- 完成分段持久化协议（出处：entry:u2）\n- 已验证回滚路径（entry:a2）";
  const s3Body = "## 阶段 3\n- 接入缓存感知切换与指标（出处：entry:u3）";

  const step1 = appendStableSegment([], {
    firstEntry: "u1",
    lastEntry: "a1",
    startedAt: 1000,
    endedAt: 1100,
    originalTokens: 18_000,
    body: s1Body,
  }, { contextWindow: 200_000 });
  const step2 = appendStableSegment(step1.segments, {
    firstEntry: "u2",
    lastEntry: "a2",
    startedAt: 2000,
    endedAt: 2100,
    originalTokens: 16_000,
    body: s2Body,
  }, { contextWindow: 200_000 });
  const step3 = appendStableSegment(step2.segments, {
    firstEntry: "u3",
    lastEntry: "a3",
    startedAt: 3000,
    endedAt: 3100,
    originalTokens: 15_000,
    body: s3Body,
  }, { contextWindow: 200_000 });

  // S1 and S2 bytes remain strictly immutable across subsequent compactions.
  assert.equal(step2.segments[0].body, s1Body);
  assert.equal(step3.segments[0].body, s1Body);
  assert.equal(step3.segments[1].body, s2Body);
  assert.equal(step3.summary, [s1Body, s2Body, s3Body].join(STABLE_SEGMENT_DELIMITER));

  // Verify the ACTUAL serialized wire request payload (not just DB rows) shares an exact
  // byte-for-byte common prefix through S1 and S1+S2 for BOTH Anthropic and OpenAI protocols!
  for (const provider of ["anthropic", "openai"] as const) {
    const req1 = serializeModelRequest(provider, step1.segments, "turn-after-s1");
    const req2 = serializeModelRequest(provider, step2.segments, "turn-after-s2");
    const req3 = serializeModelRequest(provider, step3.segments, "turn-after-s3");

    const s1Marker = JSON.stringify(s1Body).slice(1, -1);
    const s2Marker = JSON.stringify(s2Body).slice(1, -1);
    const cutAfterS1 = req1.indexOf(s1Marker) + s1Marker.length;
    assert.ok(cutAfterS1 > s1Marker.length, `${provider}: request 1 must contain S1`);
    assert.equal(
      req2.slice(0, cutAfterS1),
      req1.slice(0, cutAfterS1),
      `${provider}: S1->S2 wire request must share exact byte-for-byte prefix through S1`,
    );
    assert.equal(
      req3.slice(0, cutAfterS1),
      req1.slice(0, cutAfterS1),
      `${provider}: S1->S3 wire request must share exact byte-for-byte prefix through S1`,
    );

    const cutAfterS2 = req2.indexOf(s2Marker) + s2Marker.length;
    assert.ok(cutAfterS2 > cutAfterS1, `${provider}: request 2 must contain S2 after S1`);
    assert.equal(
      req3.slice(0, cutAfterS2),
      req2.slice(0, cutAfterS2),
      `${provider}: S2->S3 wire request must share exact byte-for-byte prefix through S1+S2`,
    );
  }

  // Simulated restart & Bridge hydration: Event::Handover with `segments` restores identically
  // and produces the exact same serialized request payload bytes as before restart.
  const base = { schema_version: 1 as const, conversation_id: "c", created_ms: 1000, source_ref: null };
  const restartSnapshot: Snapshot = {
    schema_version: 1,
    events: [
      { ...base, seq: 0, event_id: "root", parent_id: null, kind: "session_start", payload: { model: "claude" } },
      { ...base, seq: 1, event_id: "u1", parent_id: "root", kind: "input", payload: { input_seq: 1, request_hash: "h1", delivery: "prompt", content: [{ type: "text", text: "t1" }] } },
      { ...base, seq: 2, event_id: "a1", parent_id: "u1", kind: "assistant", payload: { content: [{ type: "text", text: "r1" }] } },
      { ...base, seq: 3, event_id: "u2", parent_id: "a1", kind: "input", payload: { input_seq: 2, request_hash: "h2", delivery: "prompt", content: [{ type: "text", text: "t2" }] } },
      { ...base, seq: 4, event_id: "a2", parent_id: "u2", kind: "assistant", payload: { content: [{ type: "text", text: "r2" }] } },
      { ...base, seq: 5, event_id: "u3", parent_id: "a2", kind: "input", payload: { input_seq: 3, request_hash: "h3", delivery: "prompt", content: [{ type: "text", text: "t3" }] } },
      { ...base, seq: 6, event_id: "a3", parent_id: "u3", kind: "assistant", payload: { content: [{ type: "text", text: "r3" }] } },
      { ...base, seq: 7, event_id: "u4", parent_id: "a3", kind: "input", payload: { input_seq: 4, request_hash: "h4", delivery: "prompt", content: [{ type: "text", text: "recent" }] } },
      {
        ...base,
        seq: 8,
        event_id: "ho3",
        parent_id: "u4",
        kind: "handover",
        payload: {
          from: 1,
          through: 6,
          source_first_id: "u1",
          source_last_id: "a3",
          source_first_ms: 1000,
          source_last_ms: 3100,
          history_through: 6,
          summary: step3.summary,
          segments: step3.segments,
          checkpoint: "cp3",
          keep_from: "u4",
        },
      },
    ],
    applied_input_ids: [],
    consumed_input_ids: [],
    progress_length: 0,
    checkpoint: {
      schema_version: 1,
      conversation_id: "c",
      through: 8,
      branch_head: "ho3",
      branch_id: "main",
      summary_id: "ho3",
      model: "claude",
      privacy_epoch: 1,
      pending_call_ids: [],
      pending_input_ids: [],
    },
  };
  const start: Start = {
    mode: "answer",
    conversationId: "c",
    taskId: "task",
    taskInputIds: [],
    inputs: [],
    tools: [],
    policyRef: "fixture",
    deadline: Date.now() + 60_000,
    committedThrough: 8,
    provider: "anthropic",
    apiProtocol: "anthropic_messages",
    authScheme: "x_api_key",
    endpoint: "http://127.0.0.1:1",
    model: "claude",
    contextWindow: 200_000,
    maxOutputTokens: 4_096,
    systemPrompt: "stable-system-prompt",
    volatilePrompt: "dynamic-constraints-and-state",
    blockedRanges: [],
  };
  const restartedBridge = new Bridge(new Pipe(), start, restartSnapshot);
  await restartedBridge.load(start);
  const restoredCompaction = restartedBridge.config.entries.find((e) => e.type === "compaction");
  assert.ok(restoredCompaction, "handover must hydrate as compaction entry");
  const restoredSegments = extractActiveStableSegments([restoredCompaction]);
  assert.deepEqual(restoredSegments.map((s) => s.body), [s1Body, s2Body, s3Body]);
  assert.equal(
    serializeModelRequest("anthropic", restoredSegments, "turn-after-s3"),
    serializeModelRequest("anthropic", step3.segments, "turn-after-s3"),
    "post-restart wire request payload must match pre-restart payload byte-for-byte",
  );
});

test("real continuous compaction path: activate S1 -> uncovered tail -> select/prepare S2 -> restart -> select/prepare S3 without repeating compaction entry", async () => {
  const budget = compactionBatchBudget({ contextWindow: 200_000, maxOutputTokens: 8_000 });

  // Step 1: Initial 4 turns; selectIncrementalCompactionBatch picks u1..a1 while retaining 2 recent turns.
  const u1 = userEntry("u1", null, "第一轮长上下文 ".repeat(400));
  const a1 = assistantEntry("a1", "u1", "第一轮长回复 ".repeat(400));
  const u2 = userEntry("u2", "a1", "第二轮长上下文 ".repeat(400));
  const a2 = assistantEntry("a2", "u2", "第二轮长回复 ".repeat(400));
  const u3 = userEntry("u3", "a2", "第三轮问题 ".repeat(300));
  const a3 = assistantEntry("a3", "u3", "第三轮回复 ".repeat(300));
  const u4 = userEntry("u4", "a3", "最近一轮问题");
  const a4 = assistantEntry("a4", "u4", "最近一轮回复");

  const initialEntries: FileEntry[] = [u1, a1, u2, a2, u3, a3, u4, a4];
  const batch1 = selectIncrementalCompactionBatch(initialEntries, buildProjection(initialEntries), {
    budget,
    maintain: true,
    retainTurns: 2,
    historyMaxTokens: 2_500,
    historyTargetTokens: 1_500,
  });
  assert.ok(batch1);
  assert.equal(batch1.coveredEntries[0].id, "u1");
  assert.equal(batch1.lastEntry, "a1");

  const s1Body = "## 阶段 1\n- 已确立初始约束（出处：entry:u1）";
  const step1 = appendStableSegment([], {
    firstEntry: batch1.coveredEntries[0].id,
    lastEntry: batch1.lastEntry,
    startedAt: 1000,
    endedAt: 1100,
    originalTokens: batch1.rawCoveredTokens,
    body: s1Body,
  }, { contextWindow: 200_000 });

  // Step 2: Simulate REAL activation of S1:
  // `contextEntries()` now starts with `compaction(id="cmp1", keep_from="u2")`, while the full
  // branch has `cmp1` appended AFTER `a4` (higher seq than `u2..a2`).
  const cmp1: FileEntry = {
    type: "compaction",
    id: "cmp1",
    parentId: "a4",
    timestamp: "2026-12-31T00:01:00.000Z",
    summary: step1.summary,
    firstKeptEntryId: "u2",
    tokensBefore: batch1.rawCoveredTokens,
    details: {
      checkpoint: "cp1",
      sourceFirst: "u1",
      sourceLast: "a1",
      segments: step1.segments,
    },
  };
  const u5 = userEntry("u5", "cmp1", "第五轮新消息");
  const a5 = assistantEntry("a5", "u5", "第五轮新回复");
  const afterActivate1: FileEntry[] = [cmp1, u2, a2, u3, a3, u4, a4, u5, a5];
  const fullBranchAfter1: FileEntry[] = [u1, a1, u2, a2, u3, a3, u4, a4, cmp1, u5, a5];

  // With NO prepared handover, selectIncrementalCompactionBatch MUST skip leading `cmp1` and
  // start strictly at `u2` (first uncovered turn), NEVER using `cmp1` as `coveredEntries[0]`!
  const batch2 = selectIncrementalCompactionBatch(afterActivate1, buildProjection(afterActivate1), {
    budget,
    maintain: true,
    retainTurns: 2,
    historyMaxTokens: 2_500,
    historyTargetTokens: 1_500,
  });
  assert.ok(batch2);
  assert.equal(batch2.coveredEntries[0].id, "u2", "must start at first uncovered turn after active compaction");
  assert.equal(batch2.coveredEntries.some((e) => e.type === "compaction"), false);
  assert.equal(batch2.firstEntry, "u1", "overall span firstEntry preserves S1 start");
  assert.equal(batch2.lastEntry, "a2");

  const s2Body = "## 阶段 2\n- 完成第二阶段增量实现（出处：entry:u2）";
  const priorAfter1 = extractActiveStableSegments(afterActivate1);
  assert.equal(priorAfter1.length, 1);
  assert.equal(priorAfter1[0].body, s1Body);
  const step2 = appendStableSegment(priorAfter1, {
    firstEntry: batch2.coveredEntries[0].id,
    lastEntry: batch2.lastEntry,
    startedAt: 2000,
    endedAt: 2100,
    originalTokens: batch2.rawCoveredTokens,
    body: s2Body,
  }, { contextWindow: 200_000 });
  // Validation MUST succeed against fullBranchAfter1 even though `cmp1` is appended after `a4`.
  assert.equal(validateSegmentChainCoverage(step2.segments, fullBranchAfter1).valid, true);

  // Step 3: Simulate restart & Bridge hydration with Event::Handover(S1+S2, keep_from="u3"),
  // then add a new turn u5..a5 and run selectIncrementalCompactionBatch again to produce S3.
  const base = { schema_version: 1 as const, conversation_id: "c", created_ms: 1000, source_ref: null };
  const restartSnap: Snapshot = {
    schema_version: 1,
    events: [
      { ...base, seq: 0, event_id: "root", parent_id: null, kind: "session_start", payload: { model: "claude" } },
      { ...base, seq: 1, event_id: "u1", parent_id: "root", kind: "input", payload: { input_seq: 1, request_hash: "h1", delivery: "prompt", content: [{ type: "text", text: "t1" }] } },
      { ...base, seq: 2, event_id: "a1", parent_id: "u1", kind: "assistant", payload: { content: [{ type: "text", text: "r1" }] } },
      { ...base, seq: 3, event_id: "u2", parent_id: "a1", kind: "input", payload: { input_seq: 2, request_hash: "h2", delivery: "prompt", content: [{ type: "text", text: "t2" }] } },
      { ...base, seq: 4, event_id: "a2", parent_id: "u2", kind: "assistant", payload: { content: [{ type: "text", text: "r2" }] } },
      { ...base, seq: 5, event_id: "u3", parent_id: "a2", kind: "input", payload: { input_seq: 3, request_hash: "h3", delivery: "prompt", content: [{ type: "text", text: "第三轮问题 ".repeat(300) }] } },
      { ...base, seq: 6, event_id: "a3", parent_id: "u3", kind: "assistant", payload: { content: [{ type: "text", text: "第三轮回复 ".repeat(300) }] } },
      { ...base, seq: 7, event_id: "u4", parent_id: "a3", kind: "input", payload: { input_seq: 4, request_hash: "h4", delivery: "prompt", content: [{ type: "text", text: "第四轮" }] } },
      { ...base, seq: 8, event_id: "a4", parent_id: "u4", kind: "assistant", payload: { content: [{ type: "text", text: "第四轮回复" }] } },
      {
        ...base,
        seq: 9,
        event_id: "ho2",
        parent_id: "a4",
        kind: "handover",
        payload: {
          from: 1,
          through: 4,
          source_first_id: "u1",
          source_last_id: "a2",
          source_first_ms: 1000,
          source_last_ms: 2100,
          history_through: 4,
          summary: step2.summary,
          segments: step2.segments,
          checkpoint: "cp2",
          keep_from: "u3",
        },
      },
      { ...base, seq: 10, event_id: "u5", parent_id: "ho2", kind: "input", payload: { input_seq: 5, request_hash: "h5", delivery: "prompt", content: [{ type: "text", text: "重启后新轮次" }] } },
      { ...base, seq: 11, event_id: "a5", parent_id: "u5", kind: "assistant", payload: { content: [{ type: "text", text: "重启后回复" }] } },
    ],
    applied_input_ids: [],
    consumed_input_ids: [],
    progress_length: 0,
    checkpoint: {
      schema_version: 1,
      conversation_id: "c",
      through: 11,
      branch_head: "a5",
      branch_id: "main",
      summary_id: "ho2",
      model: "claude",
      privacy_epoch: 1,
      pending_call_ids: [],
      pending_input_ids: [],
    },
  };
  const start: Start = {
    mode: "maintain",
    maintainReason: "prepare",
    conversationId: "c",
    taskInputIds: [],
    inputs: [],
    tools: [],
    policyRef: "fixture",
    deadline: Date.now() + 60_000,
    committedThrough: 11,
    provider: "anthropic",
    apiProtocol: "anthropic_messages",
    authScheme: "x_api_key",
    endpoint: "http://127.0.0.1:1",
    model: "claude",
    contextWindow: 200_000,
    maxOutputTokens: 4_096,
    systemPrompt: "stable-system-prompt",
    volatilePrompt: "dynamic-constraints-and-state",
    blockedRanges: [],
  };
  const bridge = new Bridge(new Pipe(), start, restartSnap);
  await bridge.load(start);
  const hydratedAll = bridge.config.entries;
  const ho2Entry = hydratedAll.find((e) => e.type === "compaction" && e.id === restartSnap.checkpoint.summary_id);
  assert.ok(ho2Entry && ho2Entry.type === "compaction");
  // Build post-restart context view starting with active compaction ho2 followed by kept entries u3..a5.
  const keepStartIdx = hydratedAll.findIndex((e) => e.type !== "session" && e.id === ho2Entry.firstKeptEntryId);
  assert.ok(keepStartIdx >= 0);
  const postRestartContext: FileEntry[] = [
    ho2Entry,
    ...hydratedAll.slice(keepStartIdx).filter((e) => e.type !== "compaction"),
  ];
  const batch3 = selectIncrementalCompactionBatch(postRestartContext, buildProjection(postRestartContext), {
    budget,
    maintain: true,
    retainTurns: 2,
    historyMaxTokens: 2_500,
    historyTargetTokens: 1_500,
  });
  assert.ok(batch3);
  assert.equal(batch3.coveredEntries[0].id, "u3", "post-restart next batch must start cleanly at u3");
  assert.equal(batch3.coveredEntries.some((e) => e.type === "compaction"), false);
  assert.equal(batch3.firstEntry, "u1");
  assert.equal(batch3.lastEntry, "a3");

  const s3Body = "## 阶段 3\n- 重启后继续增量推进（出处：entry:u3）";
  const step3 = appendStableSegment(extractActiveStableSegments(postRestartContext), {
    firstEntry: batch3.coveredEntries[0].id,
    lastEntry: batch3.lastEntry,
    startedAt: 3000,
    endedAt: 3100,
    originalTokens: batch3.rawCoveredTokens,
    body: s3Body,
  }, { contextWindow: 200_000 });
  // Bridge.load omits the covered turns before u3. Resolve their bounds as the engine does.
  assert.deepEqual(step3.segments.slice(0, 2), step2.segments);
  assert.equal(validateSegmentChainCoverage(step3.segments, hydratedAll).valid, false);
  const coverage = validateSegmentChainCoverage(step3.segments, hydratedAll, {
    resolveAnchor: (id) => bridge.boundary(id),
  });
  assert.deepEqual(coverage, { valid: true });

  // Rust cut_prefix removes even the original events behind keep_from. Only ho2
  // proves the order of the two prior segments; it does not supply a1/u2 seqs.
  const cropped = structuredClone(restartSnap);
  cropped.events = cropped.events.slice(5);
  cropped.anchor = {
    parent_id: "a2", parent_seq: 4, first_id: "u3", summary_id: "ho2", summary_seq: 9,
    through: 11, privacy_epoch: 1, branch_id: "main",
  };
  const restarted = new Bridge(new Pipe(), start, cropped);
  await restarted.load(start);
  assert.equal(restarted.boundary("u1")?.seq, 1);
  assert.equal(restarted.boundary("a2")?.seq, 4);
  assert.equal(restarted.boundary("a1"), undefined);
  assert.equal(restarted.boundary("u2"), undefined);
  const checkCropped = (chain: SummarySegment[]) =>
    validateSegmentChainCoverage(chain, restarted.config.entries, { resolveAnchor: (id) => restarted.boundary(id) });
  const [s1, s2, s3] = step3.segments;
  assert.deepEqual(checkCropped(step3.segments), { valid: true });
  assert.equal(checkCropped([s1]).valid, false);
  assert.equal(checkCropped([s1, { ...s2, index: s1.index }, s3]).valid, false);
  assert.equal(checkCropped([s1, { ...s2, firstEntry: "a2", lastEntry: "u2" }, s3]).valid, false);
  assert.equal(checkCropped([s1, { ...s2, firstEntry: "a1" }, s3]).valid, false);
  assert.equal(checkCropped([s1, { ...s2, lastEntry: "ghost" }, s3]).valid, false);
  assert.equal(checkCropped([s1, s3]).valid, false);
  assert.equal(checkCropped([s1, s2, { ...s3, firstEntry: "u4", lastEntry: "a4" }]).valid, false);
  assert.equal(checkCropped([s1, s2, { ...s3, lastEntry: "a2" }]).valid, false);
  const archived = appendStableSegment(step2.segments, s3, { maxSegments: 2 });
  assert.equal(archived.archivedOldest, true);
  assert.deepEqual(checkCropped(archived.segments), { valid: true });

  // An older handover may survive the cut after u3. Its true end seq must
  // remain available even though the adjacent u2 has only a known order.
  const withEarlier = structuredClone(cropped);
  const ho2 = withEarlier.events[4];
  assert.ok(ho2.kind === "handover" && withEarlier.anchor);
  for (const event of withEarlier.events.slice(4)) event.seq++;
  withEarlier.events.splice(4, 0, {
    ...base, seq: 9, event_id: "ho1", parent_id: "a4", kind: "handover",
    payload: {
      ...ho2.payload, through: 2, source_last_id: "a1", source_last_ms: 1100,
      summary: step1.summary, segments: step1.segments, checkpoint: "cp1", keep_from: "u2",
    },
  });
  ho2.parent_id = "ho1";
  withEarlier.anchor.summary_seq = ho2.seq;
  withEarlier.anchor.through = ++withEarlier.checkpoint.through;
  const earlier = new Bridge(new Pipe(), start, withEarlier);
  await earlier.load(start);
  assert.equal(earlier.boundary("a1")?.seq, 2);
  assert.equal(earlier.boundary("u2"), undefined);
  assert.deepEqual(validateSegmentChainCoverage(step3.segments, earlier.config.entries, {
    resolveAnchor: (id) => earlier.boundary(id),
  }), { valid: true });

  // Actual wire request payloads share byte-for-byte prefix across S1 -> S1+S2 -> restart -> S1+S2+S3.
  for (const provider of ["anthropic", "openai"] as const) {
    const req1 = serializeModelRequest(provider, step1.segments, "after-1");
    const req2 = serializeModelRequest(provider, step2.segments, "after-2");
    const req3 = serializeModelRequest(provider, step3.segments, "after-3");
    const s1Marker = JSON.stringify(s1Body).slice(1, -1);
    const s2Marker = JSON.stringify(s2Body).slice(1, -1);
    const cut1 = req1.indexOf(s1Marker) + s1Marker.length;
    const cut2 = req2.indexOf(s2Marker) + s2Marker.length;
    assert.equal(req2.slice(0, cut1), req1.slice(0, cut1));
    assert.equal(req3.slice(0, cut2), req2.slice(0, cut2));
  }
});

test("validateSegmentChainCoverage rejects fabricated IDs, compaction boundaries, overlaps, holes while accepting valid anchors; archiving enforces cap even for 1-2 segments", () => {
  const branch: FileEntry[] = [
    userEntry("u1", null, "turn 1"),
    assistantEntry("a1", "u1", "reply 1"),
    userEntry("u2", "a1", "turn 2"),
    assistantEntry("a2", "u2", "reply 2"),
    userEntry("u3", "a2", "turn 3"),
    assistantEntry("a3", "u3", "reply 3"),
    {
      type: "compaction",
      id: "cmp-tail",
      parentId: "a3",
      timestamp: "2026-12-31T00:02:00.000Z",
      summary: "## S1\n- entry:u1",
      firstKeptEntryId: "u2",
      tokensBefore: 2000,
    },
  ];
  const validChain: SummarySegment[] = [
    { id: "seg:1:u1..a1", index: 1, firstEntry: "u1", lastEntry: "a1", startedAt: 1, endedAt: 2, originalTokens: 2000, summaryTokens: 100, body: "## S1\n- entry:u1", archived: false },
    { id: "seg:2:u2..a2", index: 2, firstEntry: "u2", lastEntry: "a2", startedAt: 3, endedAt: 4, originalTokens: 2000, summaryTokens: 100, body: "## S2\n- entry:u2", archived: false },
  ];
  assert.equal(validateSegmentChainCoverage(validChain, branch).valid, true);

  // Rejects missing / fabricated segment boundary IDs (no silent skipping!).
  const fabricatedChain: SummarySegment[] = [
    { id: "seg:1:ghost1..ghost2", index: 1, firstEntry: "ghost1", lastEntry: "ghost2", startedAt: 1, endedAt: 2, originalTokens: 2000, summaryTokens: 100, body: "## Ghost\n- entry:u1", archived: false },
  ];
  assert.equal(validateSegmentChainCoverage(fabricatedChain, branch).valid, false);

  // Rejects a compaction event ID used as a segment boundary.
  const compactionBoundaryChain: SummarySegment[] = [
    { id: "seg:1:cmp-tail..a2", index: 1, firstEntry: "cmp-tail", lastEntry: "a2", startedAt: 1, endedAt: 4, originalTokens: 2000, summaryTokens: 100, body: "## Bad\n- entry:u2", archived: false },
  ];
  assert.equal(validateSegmentChainCoverage(compactionBoundaryChain, branch).valid, false);

  // Accepts a legitimate cropped historical anchor when verified via resolveAnchor, and rejects anchor-to-visible holes.
  const croppedBranch: FileEntry[] = [
    userEntry("u2", "anchor-parent", "turn 2"),
    assistantEntry("a2", "u2", "reply 2"),
  ];
  const anchoredValid: SummarySegment[] = [
    { id: "seg:1:old..old", index: 1, firstEntry: "old", lastEntry: "old", startedAt: 1, endedAt: 1, originalTokens: 2000, summaryTokens: 80, body: "## Anchor\n- entry:old", archived: false },
    { id: "seg:2:u2..a2", index: 2, firstEntry: "u2", lastEntry: "a2", startedAt: 2, endedAt: 3, originalTokens: 2000, summaryTokens: 80, body: "## S2\n- entry:u2", archived: false },
  ];
  assert.equal(
    validateSegmentChainCoverage(anchoredValid, croppedBranch, {
      resolveAnchor: (id) => (id === "old" ? { seq: 1 } : undefined),
    }).valid,
    true,
  );
  // Skipping u2..a2 after anchored segment creates a hole -> rejected!
  const croppedWithHole: FileEntry[] = [
    userEntry("u2", "anchor-parent", "uncovered turn 2"),
    assistantEntry("a2", "u2", "uncovered reply 2"),
    userEntry("u3", "a2", "turn 3"),
    assistantEntry("a3", "u3", "reply 3"),
  ];
  const anchoredWithHole: SummarySegment[] = [
    anchoredValid[0],
    { id: "seg:2:u3..a3", index: 2, firstEntry: "u3", lastEntry: "a3", startedAt: 4, endedAt: 5, originalTokens: 2000, summaryTokens: 80, body: "## S3\n- entry:u3", archived: false },
  ];
  assert.equal(
    validateSegmentChainCoverage(anchoredWithHole, croppedWithHole, {
      resolveAnchor: (id) => (id === "old" ? { seq: 1 } : undefined),
    }).valid,
    false,
  );

  // Rejects uncovered hole (u2..a2 skipped between S1 and S3).
  const holeChain: SummarySegment[] = [
    validChain[0],
    { id: "seg:2:u3..a3", index: 2, firstEntry: "u3", lastEntry: "a3", startedAt: 5, endedAt: 6, originalTokens: 2000, summaryTokens: 100, body: "## S3\n- entry:u3", archived: false },
  ];
  assert.equal(validateSegmentChainCoverage(holeChain, branch).valid, false);

  // Rejects overlapping ranges (S2 starts at a1 which is already in S1).
  const overlapChain: SummarySegment[] = [
    validChain[0],
    { id: "seg:2:a1..a2", index: 2, firstEntry: "a1", lastEntry: "a2", startedAt: 2, endedAt: 4, originalTokens: 2000, summaryTokens: 100, body: "## S2\n- entry:a1", archived: false },
  ];
  assert.equal(validateSegmentChainCoverage(overlapChain, branch).valid, false);

  // Legacy single summary fallback works without `segments`, while closed episode boundary resets chain.
  const legacyPrepared = extractPreparedStableSegments({
    firstEntry: "u1",
    lastEntry: "a1",
    startedAt: 1,
    endedAt: 2,
    body: "## Legacy\n- entry:u1",
  });
  assert.equal(legacyPrepared.length, 1);
  assert.equal(legacyPrepared[0].firstEntry, "u1");
  const closedEpisodeEntry: FileEntry = {
    type: "compaction",
    id: "cmp-ep",
    parentId: null,
    timestamp: "2026-12-31T00:00:00.000Z",
    summary: "## Closed Topic\n- entry:u1",
    firstKeptEntryId: "u2",
    tokensBefore: 4000,
    details: { sourceFirst: "u1", sourceLast: "a1", episode: "ep-1" },
  };
  assert.deepEqual(extractActiveStableSegments([closedEpisodeEntry]), []);

  // Bounded archiving: exceeding MAX_STABLE_SEGMENTS archives oldest 2 segments deterministically
  // into a provenance index (keeping entry:<id> refs) without mutating newer segments.
  let segs: SummarySegment[] = [];
  let archivedFlag = false;
  for (let i = 1; i <= MAX_STABLE_SEGMENTS + 2; i++) {
    const res = appendStableSegment(segs, {
      firstEntry: `u${i}`,
      lastEntry: `a${i}`,
      startedAt: i * 1000,
      endedAt: i * 1000 + 500,
      originalTokens: 12_000,
      body: `## 阶段 ${i}\n- 关键决定 ${i}（出处：entry:u${i}）`,
    }, { contextWindow: 200_000 });
    segs = res.segments;
    archivedFlag ||= res.archivedOldest;
  }
  assert.equal(archivedFlag, true);
  assert.ok(segs.length <= MAX_STABLE_SEGMENTS);
  assert.equal(segs[0].archived, true);
  assert.ok(segs[0].body.includes("entry:u1"), "archived provenance index must retain original entry refs");
  assert.equal(segs.at(-1)?.archived, false);
  assert.ok(segs.at(-1)?.body.includes(`entry:u${MAX_STABLE_SEGMENTS + 2}`));

  // Token cap MUST ALSO hold when only 1–2 oversized segments exist (e.g. giant legacy summary + new segment).
  const hugeLegacy: SummarySegment = {
    id: "seg:1:u1..a1",
    index: 1,
    firstEntry: "u1",
    lastEntry: "a1",
    startedAt: 1,
    endedAt: 2,
    originalTokens: 60_000,
    summaryTokens: 4_000,
    body: "## 超长旧摘要\n" + "- 历史条目记录（出处：entry:u1）\n".repeat(450),
    archived: false,
  };
  const twoSegCapped = appendStableSegment([hugeLegacy], {
    firstEntry: "u2",
    lastEntry: "a2",
    startedAt: 3,
    endedAt: 4,
    originalTokens: 12_000,
    body: "## 新段\n- 新结论（出处：entry:u2）",
  }, { maxTotalTokens: 2_048 });
  assert.equal(twoSegCapped.archivedOldest, true);
  assert.ok(tokens(twoSegCapped.summary) <= 2_048, "2-segment total must stay within maxTotalTokens");
  assert.ok(twoSegCapped.summary.includes("entry:u1"));
  assert.ok(twoSegCapped.summary.includes("entry:u2"));

  const oneSegCapped = appendStableSegment([], {
    firstEntry: "u1",
    lastEntry: "a1",
    startedAt: 1,
    endedAt: 2,
    originalTokens: 60_000,
    body: "## 超长单段\n" + "- 超大单段内容（出处：entry:u1）\n".repeat(500),
  }, { maxTotalTokens: 2_048 });
  assert.equal(oneSegCapped.archivedOldest, true);
  assert.ok(tokens(oneSegCapped.summary) <= 2_048, "1-segment total must stay within maxTotalTokens");
  assert.ok(oneSegCapped.summary.includes("entry:u1"));
});

// ============================================================================
// Pillar 3: Cache-Aware Compaction Activation & Warm-Prefix Protection
// ============================================================================

test("decideCompactionActivation and isWarmCacheWithHeadroom cover hot, cold, unknown, model-change, short-repeat, and hard-limit cases", () => {
  const now = 1_700_000_600_000;
  const hotTelemetry: CacheTelemetry = {
    model: "claude-sonnet",
    connectionId: "conn-1",
    knownSamples: 5,
    cacheHitSamples: 5,
    avgCacheReadRatio: 0.887,
    lastCacheReadTokens: 120_000,
    lastInputTokens: 135_000,
    lastAnswerAt: now - 25_000, // 25s ago -> hot repeat
    modelOrRouteChanged: false,
  };

  // 1) Hot session with safe headroom (72% pressure, modest saving) defers switching to protect warm prefix.
  const hotDefer = decideCompactionActivation({
    unfit: false,
    currentTokens: 144_000,
    postSwapTokens: 112_000,
    contextWindow: 200_000,
    hardLimit: 185_000,
    explicitTopic: false,
    telemetry: hotTelemetry,
    nowMs: now,
  });
  assert.equal(hotDefer.decision, "defer_hot_cache");
  assert.equal(hotDefer.reason, "defer_hot_cache_headroom");
  assert.equal(hotDefer.cacheState, "hot");
  assert.equal(
    isWarmCacheWithHeadroom({
      telemetry: hotTelemetry,
      currentTokens: 144_000,
      contextWindow: 200_000,
      hardLimit: 185_000,
      unfit: false,
      nowMs: now,
    }),
    true,
  );

  // 2) Short-interval repeated requests (10s apart) keep deferring while warm, until either headroom
  //    drops low (>=85%) or net savings justify prefix rebuild.
  const shortRepeat = decideCompactionActivation({
    unfit: false,
    currentTokens: 150_000,
    postSwapTokens: 120_000,
    contextWindow: 200_000,
    hardLimit: 185_000,
    explicitTopic: false,
    telemetry: { ...hotTelemetry, lastAnswerAt: now - 10_000 },
    nowMs: now,
  });
  assert.equal(shortRepeat.decision, "defer_hot_cache");

  const lowHeadroom = decideCompactionActivation({
    unfit: false,
    currentTokens: 174_000, // 87% >= 85%
    postSwapTokens: 110_000,
    contextWindow: 200_000,
    hardLimit: 185_000,
    explicitTopic: false,
    telemetry: hotTelemetry,
    nowMs: now,
  });
  assert.equal(lowHeadroom.decision, "activate");
  assert.equal(lowHeadroom.reason, "headroom_low");

  const worthRebuild = decideCompactionActivation({
    unfit: false,
    currentTokens: 150_000,
    postSwapTokens: 50_000, // saves 100k (>= 50% and >= postSwap * 0.55)
    contextWindow: 200_000,
    hardLimit: 185_000,
    explicitTopic: false,
    telemetry: hotTelemetry,
    nowMs: now,
  });
  assert.equal(worthRebuild.decision, "activate");
  assert.equal(worthRebuild.reason, "rebuild_worth_it");

  // 3) Cold session (idle >= 5 min) activates prepared handover cleanly.
  const cold = decideCompactionActivation({
    unfit: false,
    currentTokens: 130_000,
    postSwapTokens: 90_000,
    contextWindow: 200_000,
    hardLimit: 185_000,
    explicitTopic: false,
    telemetry: { ...hotTelemetry, lastAnswerAt: now - CACHE_COLD_IDLE_MS - 60_000 },
    nowMs: now,
  });
  assert.equal(cold.decision, "activate");
  assert.equal(cold.reason, "cold_session");
  assert.equal(cold.cacheState, "cold");

  // 4) Missing/failed usage (`knownSamples === 0`) is treated strictly as `unknown`, NEVER confirmed miss.
  const unknownTelemetry: CacheTelemetry = {
    model: "claude-sonnet",
    knownSamples: 0,
    cacheHitSamples: 0,
    avgCacheReadRatio: undefined,
    modelOrRouteChanged: false,
  };
  const unknownLowPressure = decideCompactionActivation({
    unfit: false,
    currentTokens: 120_000, // 60% < 75%
    postSwapTokens: 80_000,
    contextWindow: 200_000,
    hardLimit: 185_000,
    explicitTopic: false,
    telemetry: unknownTelemetry,
    nowMs: now,
  });
  assert.equal(unknownLowPressure.cacheState, "unknown");
  assert.equal(unknownLowPressure.decision, "skip_no_benefit");

  const unknownHighPressure = decideCompactionActivation({
    unfit: false,
    currentTokens: 156_000, // 78% >= 75%
    postSwapTokens: 90_000,
    contextWindow: 200_000,
    hardLimit: 185_000,
    explicitTopic: false,
    telemetry: unknownTelemetry,
    nowMs: now,
  });
  assert.equal(unknownHighPressure.cacheState, "unknown");
  assert.equal(unknownHighPressure.decision, "activate");
  assert.equal(unknownHighPressure.reason, "unknown_usage_conservative");

  // 5) Model or route change invalidates prior prefix -> activates immediately.
  const modelChanged = decideCompactionActivation({
    unfit: false,
    currentTokens: 130_000,
    postSwapTokens: 100_000,
    contextWindow: 200_000,
    hardLimit: 185_000,
    explicitTopic: false,
    telemetry: { ...hotTelemetry, modelOrRouteChanged: true },
    nowMs: now,
  });
  assert.equal(modelChanged.cacheState, "invalidated");
  assert.equal(modelChanged.decision, "activate");
  assert.equal(modelChanged.reason, "prefix_invalidated_model_change");
  assert.equal(
    isWarmCacheWithHeadroom({
      telemetry: { ...hotTelemetry, modelOrRouteChanged: true },
      currentTokens: 130_000,
      contextWindow: 200_000,
      hardLimit: 185_000,
      unfit: false,
      nowMs: now,
    }),
    false,
  );

  // 6) Hard limit, explicit topic, and privacy/rule change ALWAYS override hot cache protection.
  const hardLimit = decideCompactionActivation({
    unfit: true,
    currentTokens: 188_000,
    postSwapTokens: 140_000,
    contextWindow: 200_000,
    hardLimit: 185_000,
    explicitTopic: false,
    telemetry: hotTelemetry,
    nowMs: now,
  });
  assert.equal(hardLimit.decision, "activate");
  assert.equal(hardLimit.reason, "hard_limit");

  const topic = decideCompactionActivation({
    unfit: false,
    currentTokens: 80_000,
    postSwapTokens: 60_000,
    contextWindow: 200_000,
    hardLimit: 185_000,
    explicitTopic: true,
    telemetry: hotTelemetry,
    nowMs: now,
  });
  assert.equal(topic.decision, "activate");
  assert.equal(topic.reason, "explicit_topic");

  const privacy = decideCompactionActivation({
    unfit: false,
    currentTokens: 80_000,
    postSwapTokens: 60_000,
    contextWindow: 200_000,
    hardLimit: 185_000,
    explicitTopic: false,
    privacyOrRuleChanged: true,
    telemetry: hotTelemetry,
    nowMs: now,
  });
  assert.equal(privacy.decision, "activate");
  assert.equal(privacy.reason, "privacy_or_rule_change");
});
