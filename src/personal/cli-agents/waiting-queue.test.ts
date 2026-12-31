import { describe, expect, it } from "vitest";
import { CLI_LIMITS, SUMMARY_MAX, type CliDeviceView, type CliRequestView, type CliSessionKey, type CliSessionView } from "../../../shared/cli-agents";
import { BOARD_MAX_WAITING, type CliBoardWaitingItem } from "../../../shared/cli-board";
import type { RecordRow } from "../api";
import approvalCases from "./__fixtures__/approval-cases.json";
import {
  analyzePermissionEdits,
  botApprovalSince,
  botApprovalWaitingId,
  buildLiveBoardWaiting,
  buildWaitingQueue,
  findWaitingItemForTarget,
  formatAgentSessionMeta,
  formatAgentSheetTitle,
  formatAgentWaitingLine,
  formatBotApprovalLine,
  formatRequestWaitingLine,
  formatWaitingCountBadge,
  formatWaitingRemainingLabel,
  isDetailTruncated,
  isGuidanceUncertainError,
  isPermissionRequestIncomplete,
  isSummaryTruncated,
  liveWaitingFeedSignature,
  nextAutoAdvanceSheetItem,
  nextWaitingExpiryAt,
  parsePermissionDetail,
  permissionRequestResult,
  resolvePinnedWaitingId,
  shortenHomeDir,
  shouldFetchAgentWaiting,
  snoozeQueueItem,
  splitQuestionHeading,
} from "./waiting-queue";

const KEY_1 = "dev1:claude:sess-1" as CliSessionKey;
const KEY_2 = "dev1:codex:sess-2" as CliSessionKey;
const KEY_3 = "dev2:agy:sess-3" as CliSessionKey;

function makeBoardItem(overrides: Partial<CliBoardWaitingItem> = {}): CliBoardWaitingItem {
  return {
    id: "request:req-1",
    sessionKey: KEY_1,
    sessionTitle: "登录接口限流方案",
    kind: "request",
    text: "Bash：git push origin fix/login-limit",
    since: 1_000_000,
    requestId: "req-1",
    requestKind: "permission",
    tool: "Bash",
    ...overrides,
  };
}

function makeRequest(overrides: Partial<CliRequestView> = {}): CliRequestView {
  return {
    id: "req-1",
    key: KEY_1,
    kind: "permission",
    tool: "Bash",
    summary: "git push origin fix/login-limit",
    detail: JSON.stringify({ command: "git push origin fix/login-limit" }),
    always: true,
    createdAt: 1_000_000,
    expiresAt: 2_000_000,
    ...overrides,
  };
}

function makeSession(overrides: Partial<CliSessionView> = {}): CliSessionView {
  return {
    key: KEY_1,
    deviceId: "dev1",
    engine: "claude",
    nativeId: "sess-1",
    configDir: "~/.claude",
    cwd: "/Users/dev/work/nex_bot",
    repoRoot: "/Users/dev/work/nex_bot",
    title: "登录接口限流方案",
    state: "waiting",
    lastActivityAt: 1_000_000,
    hidden: false,
    online: true,
    ...overrides,
  };
}

function makeDevice(overrides: Partial<CliDeviceView> = {}): CliDeviceView {
  return {
    id: "dev1",
    name: "MacBook Pro",
    online: true,
    cliAgents: null,
    ...overrides,
  };
}

function makeApproval(overrides: Partial<RecordRow> = {}): RecordRow {
  return {
    id: "ap-1",
    bot_id: "bot-1",
    task_id: "task-1",
    tool_name: "connector.call",
    argument_hash: "hash-1",
    arguments_json: '{"action":"feishu.send"}',
    authorization_snapshot_json: "{}",
    remember_label: "发送飞书消息",
    created_at: 1_010_000,
    ...overrides,
  };
}

describe("waiting-queue one-line formatting", () => {
  it("formats every Agent waiting type per spec", () => {
    expect(formatAgentWaitingLine(makeBoardItem(), makeRequest())).toBe("要运行 git push origin fix/login-limit");

    const editItem = makeBoardItem({
      id: "request:req-edit",
      requestId: "req-edit",
      tool: "Edit",
      text: "Edit：server/auth/rate-limit.ts",
    });
    const editReq = makeRequest({
      id: "req-edit",
      tool: "Edit",
      summary: "server/auth/rate-limit.ts",
      detail: JSON.stringify({
        file_path: "D:\\ProgrammingProjects\\nex_bot\\server\\auth\\rate-limit.ts",
        old_string: "a",
        new_string: "b",
      }),
    });
    expect(formatAgentWaitingLine(editItem, editReq)).toBe("要修改 rate-limit.ts");
    expect(formatAgentSheetTitle(editItem, editReq)).toBe("要修改 rate-limit.ts");

    const corePrefixItem = makeBoardItem({
      id: "request:req-core",
      requestId: "req-core",
      tool: "nexbot:supervisor",
      text: "需要确认继续执行",
    });
    const corePrefixReq = makeRequest({
      id: "req-core",
      tool: "nexbot:supervisor",
      summary: "需要确认继续执行",
      detail: undefined,
    });
    expect(formatAgentWaitingLine(corePrefixItem, corePrefixReq)).toBe("需要确认继续执行");
    expect(formatAgentSheetTitle(corePrefixItem, corePrefixReq)).toBe("需要你的批准");

    const otherToolItem = makeBoardItem({
      id: "request:req-tool",
      requestId: "req-tool",
      tool: "WebFetch",
      text: "WebFetch：https://example.com",
    });
    expect(formatAgentWaitingLine(otherToolItem)).toBe("要使用 WebFetch");
    expect(formatAgentSheetTitle(otherToolItem)).toBe("要使用 WebFetch");

    const questionItem = makeBoardItem({
      id: "request:req-q",
      requestId: "req-q",
      requestKind: "question",
      tool: "AskUserQuestion",
      question: "待办列表按什么分组？",
      text: "待办列表按什么分组？",
    });
    expect(formatAgentWaitingLine(questionItem)).toBe("待办列表按什么分组？");
    expect(formatAgentSheetTitle(questionItem)).toBe("待办列表按什么分组？");

    const secretItem = makeBoardItem({
      id: "request:req-sec",
      requestId: "req-sec",
      requestKind: "secret-fill",
      tool: "secret.fill",
      text: "登录生产环境数据库",
    });
    expect(formatAgentWaitingLine(secretItem)).toBe("要用到密钥：登录生产环境数据库");

    const decideItem = makeBoardItem({
      id: "decide:d-1",
      kind: "decide",
      requestId: undefined,
      requestKind: undefined,
      tool: undefined,
      text: "回滚到上一个版本还是继续修复？",
    });
    expect(formatAgentWaitingLine(decideItem)).toBe("回滚到上一个版本还是继续修复？");

    const errorItem = makeBoardItem({
      id: "error:s-1",
      kind: "error",
      requestId: undefined,
      requestKind: undefined,
      tool: undefined,
      text: "端口被占用\n第二行堆栈",
    });
    expect(formatAgentWaitingLine(errorItem)).toBe("出错了：任务未能完成，请稍后再试。");
  });

  it("formats live CliRequestView lines and Bot approvals cleanly", () => {
    expect(formatRequestWaitingLine(makeRequest())).toBe("要运行 git push origin fix/login-limit");
    expect(formatBotApprovalLine(makeApproval())).toBe("要发送飞书消息");
    expect(formatBotApprovalLine(makeApproval({ remember_label: undefined, tool_name: "secret.delete" }))).toBe("要删除密钥");
    expect(
      formatBotApprovalLine(
        makeApproval({
          remember_label: "允许群「测试群」使用《经典语句》",
        }),
      ),
    ).toBe("允许群「测试群」使用《经典语句》");
    expect(
      formatBotApprovalLine(
        makeApproval({
          tool_name: "plan.propose",
          remember_label: undefined,
          arguments_json: JSON.stringify({ title: "把评审会改到下周一" }),
        }),
      ),
    ).toBe("要确认计划：把评审会改到下周一");
  });

  it("formats session meta without stray dots when project or device is missing", () => {
    expect(formatAgentSessionMeta(makeSession(), makeDevice())).toBe("nex_bot · MacBook Pro");
    expect(formatAgentSessionMeta(makeSession({ cwd: "", repoRoot: "" }), makeDevice())).toBe("MacBook Pro");
    expect(formatAgentSessionMeta(makeSession(), undefined)).toBe("nex_bot");
    expect(formatAgentSessionMeta(undefined, undefined)).toBe("");
  });
});

describe("buildWaitingQueue sorting, filtering, snoozes, and badges", () => {
  it("counts by item (not session), sorts oldest first, and filters external_group approvals", () => {
    const req1 = makeBoardItem({ id: "request:r1", requestId: "r1", sessionKey: KEY_1, since: 3000 });
    const req2 = makeBoardItem({ id: "request:r2", requestId: "r2", sessionKey: KEY_1, since: 1000 });
    const botApproval = makeApproval({ id: "a1", bot_id: "bot-1", created_at: 2000 });
    const externalApproval = makeApproval({ id: "a2", bot_id: "bot-1", external_group: 1, created_at: 500 });
    const planApproval = makeApproval({
      id: "a3",
      bot_id: "bot-2",
      tool_name: "plan.propose",
      remember_label: undefined,
      arguments_json: JSON.stringify({ title: "重构计划" }),
      created_at: 4000,
    });

    const result = buildWaitingQueue({
      boardWaiting: [req1, req2],
      requests: [makeRequest({ id: "r1" }), makeRequest({ id: "r2", summary: "npm test" })],
      sessions: [makeSession()],
      devices: [makeDevice()],
      approvals: [botApproval, externalApproval, planApproval],
      bots: [
        { id: "bot-1", name: "研究伙伴" },
        { id: "bot-2", name: "工作助手" },
      ],
      snoozes: {},
      now: 5000,
    });

    expect(result.items.map((item) => item.id)).toEqual([
      "request:r2",
      botApprovalWaitingId("a1"),
      "request:r1",
      botApprovalWaitingId("a3"),
    ]);
    expect(result.items[0]!.canHandleInSheet).toBe(true);
    expect(result.items[1]!.canHandleInSheet).toBe(true);
    expect(result.items[3]!.canHandleInSheet).toBe(false);
    expect(result.truncated).toBe(false);
  });

  it("removes snoozed Agent and Bot items using the shared snooze map and counts them", () => {
    const agentItem = makeBoardItem({ id: "request:r1", requestId: "r1", since: 1000 });
    const botApproval = makeApproval({ id: "a1", created_at: 2000 });
    const initial = buildWaitingQueue({
      boardWaiting: [agentItem],
      approvals: [botApproval],
      bots: [{ id: "bot-1", name: "研究伙伴" }],
      snoozes: {},
      now: 10_000,
    });

    let snoozes = snoozeQueueItem({}, initial.items[0]!, 10_000);
    snoozes = snoozeQueueItem(snoozes, initial.items[1]!, 10_000);

    const hidden = buildWaitingQueue({
      boardWaiting: [agentItem],
      approvals: [botApproval],
      bots: [{ id: "bot-1", name: "研究伙伴" }],
      snoozes,
      now: 20_000,
    });
    expect(hidden.items).toHaveLength(0);
    expect(hidden.snoozedCount).toBe(2);

    // After 1 hour, items reappear.
    const restored = buildWaitingQueue({
      boardWaiting: [agentItem],
      approvals: [botApproval],
      bots: [{ id: "bot-1", name: "研究伙伴" }],
      snoozes,
      now: 10_000 + 60 * 60 * 1000 + 1,
    });
    expect(restored.items).toHaveLength(2);
    expect(restored.snoozedCount).toBe(0);
  });

  it("pins the currently shown item even when an older or newer item arrives", () => {
    const items = [{ id: "a" }, { id: "b" }, { id: "c" }];
    expect(resolvePinnedWaitingId(items, "b")).toBe("b");
    expect(resolvePinnedWaitingId(items, "gone")).toBe("a");
    expect(resolvePinnedWaitingId([], "b")).toBeNull();
  });

  it("flags truncation at 30 board items and formats count badges per spec", () => {
    const thirty = Array.from({ length: BOARD_MAX_WAITING }, (_, idx) =>
      makeBoardItem({ id: `request:r-${idx}`, requestId: `r-${idx}`, since: 1000 + idx }),
    );
    const result = buildWaitingQueue({ boardWaiting: thirty, snoozes: {}, now: 5000 });
    expect(result.truncated).toBe(true);
    expect(formatWaitingCountBadge(result.items.length, result.truncated)).toBe("30+ 件");
    expect(formatWaitingRemainingLabel(result.items.length, result.truncated)).toBe("还有 30+ 件");

    expect(formatWaitingCountBadge(0, false)).toBe("");
    expect(formatWaitingCountBadge(1, false)).toBe("");
    expect(formatWaitingCountBadge(2, false)).toBe("2 件");
    expect(formatWaitingRemainingLabel(1, false)).toBe("");
    expect(formatWaitingRemainingLabel(2, false)).toBe("还有 1 件");
  });

  it("gates Agent waiting fetches on either needsYou or waiting > 0", () => {
    expect(shouldFetchAgentWaiting(undefined)).toBe(false);
    expect(shouldFetchAgentWaiting({ waiting: 0, needsYou: 0 })).toBe(false);
    expect(shouldFetchAgentWaiting({ waiting: 1, needsYou: 0 })).toBe(true);
    expect(shouldFetchAgentWaiting({ waiting: 0, needsYou: 1 })).toBe(true);
  });

  it("routes decide, error, and secret without card directly to session instead of empty sheet", () => {
    const result = buildWaitingQueue({
      boardWaiting: [
        makeBoardItem({ id: "decide:d1", kind: "decide", requestId: undefined, requestKind: undefined, since: 1 }),
        makeBoardItem({ id: "error:e1", kind: "error", requestId: undefined, requestKind: undefined, since: 2 }),
        makeBoardItem({ id: "request:sec1", requestId: "sec1", requestKind: "secret-fill", since: 3 }),
        makeBoardItem({ id: "request:sec2", requestId: "sec2", requestKind: "secret-fill", since: 4 }),
      ],
      requests: [
        makeRequest({
          id: "sec2",
          kind: "secret-fill",
          secret: {
            requestId: "t1",
            kind: "fill",
            scene: "部署",
            form: { fields: [] },
            update: false,
            expiresAt: 9_999_999,
            status: "pending",
          },
        }),
      ],
      snoozes: {},
      now: 5000,
    });
    expect(result.items.map((item) => item.canHandleInSheet)).toEqual([false, false, false, true]);
  });

  it("opens notification sheet only when the target session or bot has a unique waiting item", () => {
    const result = buildWaitingQueue({
      boardWaiting: [
        makeBoardItem({ id: "error:e1", kind: "error", sessionKey: KEY_2, requestId: undefined, requestKind: undefined, since: 100 }),
        makeBoardItem({ id: "request:r1", sessionKey: KEY_2, requestId: "r1", since: 200 }),
        makeBoardItem({ id: "request:r2", sessionKey: KEY_3, requestId: "r2", since: 300 }),
      ],
      approvals: [
        makeApproval({ id: "a1", bot_id: "bot-1", created_at: 400 }),
        makeApproval({ id: "a2", bot_id: "bot-multi", created_at: 410 }),
        makeApproval({ id: "a3", bot_id: "bot-multi", created_at: 420 }),
      ],
      bots: [
        { id: "bot-1", name: "研究伙伴" },
        { id: "bot-multi", name: "工作助手" },
      ],
      snoozes: {},
      now: 5000,
    });

    // KEY_2 has 2 waiting items (error + request) -> ambiguous, open session instead of sheet.
    expect(findWaitingItemForTarget(result.items, { kind: "cli", sessionKey: KEY_2 })).toBeUndefined();
    // KEY_3 has a unique actionable request -> open sheet.
    expect(findWaitingItemForTarget(result.items, { kind: "cli", sessionKey: KEY_3 })?.id).toBe("request:r2");
    // bot-1 has 1 approval -> open sheet; bot-multi has 2 approvals -> open chat.
    expect(findWaitingItemForTarget(result.items, { kind: "bot", botId: "bot-1" })?.id).toBe("approval:a1");
    expect(findWaitingItemForTarget(result.items, { kind: "bot", botId: "bot-multi" })).toBeUndefined();
    expect(findWaitingItemForTarget(result.items, { kind: "bot", botId: "bot-none" })).toBeUndefined();
  });

  it("skips secret, decide, error, and plan items during continuous sheet advance and closes only when none remain", () => {
    const perm = makeBoardItem({ id: "request:p1", requestId: "p1", since: 400 });
    const err = makeBoardItem({ id: "error:e1", kind: "error", requestId: undefined, requestKind: undefined, since: 100 });
    const decide = makeBoardItem({ id: "decide:d1", kind: "decide", requestId: undefined, requestKind: undefined, since: 200 });
    const secret = makeBoardItem({ id: "request:s1", requestId: "s1", requestKind: "secret-fill", since: 300 });
    const secretReq = makeRequest({
      id: "s1",
      kind: "secret-fill",
      secret: {
        requestId: "sec-1",
        kind: "fill",
        scene: "部署",
        form: { fields: [] },
        update: false,
        expiresAt: 9_999_999,
        status: "pending",
      },
    });
    const plan = makeApproval({
      id: "ap-plan",
      tool_name: "plan.propose",
      created_at: 350,
    });

    // Mixed queue: error, decide, secret, plan come earlier -> skip them and advance to permission p1!
    const mixed = buildWaitingQueue({
      boardWaiting: [err, decide, secret, perm],
      requests: [secretReq],
      approvals: [plan],
      bots: [{ id: "bot-1", name: "工作助手" }],
      snoozes: {},
      now: 5000,
    });
    expect(nextAutoAdvanceSheetItem(mixed.items)?.id).toBe("request:p1");

    // Only non-sheet items remain -> close sheet (null).
    const onlyNonSheet = buildWaitingQueue({
      boardWaiting: [err, decide, secret],
      requests: [secretReq],
      approvals: [plan],
      bots: [{ id: "bot-1", name: "工作助手" }],
      snoozes: {},
      now: 5000,
    });
    expect(nextAutoAdvanceSheetItem(onlyNonSheet.items)).toBeNull();
  });

  it("handles decide items with options in-sheet and skips them once answered or without options", () => {
    const decideWithOptions = makeBoardItem({
      id: "decide:d-opt",
      kind: "decide",
      dispatchId: "d-opt",
      requestId: undefined,
      requestKind: undefined,
      since: 150,
    });
    const perm = makeBoardItem({ id: "request:p1", requestId: "p1", since: 300 });
    const collabWithOptions = {
      id: "d-opt",
      botId: "bot-1",
      title: "登录接口限流",
      status: "needs_user" as const,
      lead: { type: "session" as const, sessionKey: KEY_1 },
      members: [],
      requests: [],
      question: "Redis 断开的那几秒怎么办？",
      questionId: "q-1",
      options: [
        { label: "先放行", detail: "用户无感，短时间没有限流" },
        { label: "先拦住", detail: "更安全，这几秒登不上" },
      ],
      changes: null,
      createdAt: 100,
      endedAt: null,
    };

    const withOptions = buildWaitingQueue({
      boardWaiting: [decideWithOptions, perm],
      collaborations: [collabWithOptions],
      bots: [{ id: "bot-1", name: "工作助手" }],
      snoozes: {},
      now: 5000,
    });
    expect(withOptions.items[0]?.canHandleInSheet).toBe(true);
    expect(withOptions.items[0]?.title).toBe("工作助手");
    expect(withOptions.items[0]?.side === "agent" && withOptions.items[0]?.bot?.id).toBe("bot-1");
    expect(nextAutoAdvanceSheetItem(withOptions.items)?.id).toBe("decide:d-opt");

    const answered = buildWaitingQueue({
      boardWaiting: [decideWithOptions, perm],
      collaborations: [{ ...collabWithOptions, answer: { text: "先放行", at: 4000, pending: true } }],
      snoozes: {},
      now: 5000,
    });
    expect(answered.items.map((item) => item.id)).toEqual(["request:p1"]);
  });

  it("derives bot approval since from expires_at - 24h when created_at is absent", () => {
    const ttl = 24 * 60 * 60 * 1000;
    const withoutCreated = makeApproval({ id: "a-exp", created_at: undefined, expires_at: 10_000 + ttl });
    expect(botApprovalSince(withoutCreated)).toBe(10_000);
    const withCreated = makeApproval({ id: "a-cre", created_at: 8_000, expires_at: 10_000 + ttl });
    expect(botApprovalSince(withCreated)).toBe(8_000);

    // An approval without created_at sorts chronologically alongside Agent items instead of always at 0.
    const olderAgent = makeBoardItem({ id: "request:old", requestId: "old", since: 5_000 });
    const result = buildWaitingQueue({
      boardWaiting: [olderAgent],
      approvals: [withoutCreated],
      bots: [{ id: "bot-1", name: "工作助手" }],
      snoozes: {},
      now: 12_000,
    });
    expect(result.items.map((item) => item.id)).toEqual(["request:old", "approval:a-exp"]);
  });

  it("computes the earliest future expiry across snoozes, requests, and approvals", () => {
    const snoozes = { "request:r1": { until: 30_000, sig: "x" }, "request:expired": { until: 5_000, sig: "y" } };
    const req = makeRequest({ id: "r2", expiresAt: 20_000 });
    const ap = makeApproval({ id: "a1", expires_at: 40_000 });
    expect(nextWaitingExpiryAt({ snoozes, requests: [req], approvals: [ap], now: 10_000 })).toBe(20_000);
    expect(nextWaitingExpiryAt({ snoozes: {}, requests: [], approvals: [], now: 10_000 })).toBeNull();
  });

  it("builds live board waiting items matching Core eligibility (online, not hidden/archived/deleted)", () => {
    const kOffline = "dev1:claude:off" as CliSessionKey;
    const kHidden = "dev1:claude:hid" as CliSessionKey;
    const kArchived = "dev1:claude:arc" as CliSessionKey;
    const kWbArchived = "dev1:claude:wbarc" as CliSessionKey;
    const kWbDeleted = "dev1:claude:wbdel" as CliSessionKey;

    const live = buildLiveBoardWaiting({
      requests: [
        makeRequest({ id: "r-ok", key: KEY_1, createdAt: 1000, expiresAt: 50_000 }),
        makeRequest({ id: "r-off", key: kOffline, createdAt: 1001, expiresAt: 50_000 }),
        makeRequest({ id: "r-hid", key: kHidden, createdAt: 1002, expiresAt: 50_000 }),
        makeRequest({ id: "r-arc", key: kArchived, createdAt: 1003, expiresAt: 50_000 }),
        makeRequest({ id: "r-wbarc", key: kWbArchived, createdAt: 1004, expiresAt: 50_000 }),
        makeRequest({ id: "r-wbdel", key: kWbDeleted, createdAt: 1005, expiresAt: 50_000 }),
      ],
      sessions: [
        makeSession({ key: KEY_1 }),
        makeSession({ key: KEY_2, title: "支付对账" }),
        makeSession({ key: kOffline, online: false }),
        makeSession({ key: kHidden, hidden: true }),
        makeSession({ key: kArchived, archived: true }),
        makeSession({ key: kWbArchived }),
        makeSession({ key: kWbDeleted }),
      ],
      workbench: new Map([
        [kWbArchived, { title: "已归档工作台", archived: true }],
        [kWbDeleted, { title: "已删除工作台", deleted: true }],
      ]),
      attention: new Map([
        [KEY_2, { key: KEY_2, phase: "error", rank: 1, since: 2000, counted: true, error: "超时" }],
        [kOffline, { key: kOffline, phase: "error", rank: 2, since: 2100, counted: true, error: "离线错" }],
        [kArchived, { key: kArchived, phase: "error", rank: 3, since: 2200, counted: true, error: "归档错" }],
        [kWbArchived, { key: kWbArchived, phase: "error", rank: 4, since: 2300, counted: true, error: "工作台归档" }],
        [kWbDeleted, { key: kWbDeleted, phase: "error", rank: 5, since: 2400, counted: true, error: "工作台删除" }],
      ]),
      now: 5000,
    });
    expect(live.map((w) => w.id)).toEqual([`error:${KEY_2}`, "request:r-ok"]);
    expect(liveWaitingFeedSignature({ scope: "s", boardWaiting: [], requests: [], sessions: [], devices: [] })).toBe("");
  });
});

describe("parsePermissionDetail structured rendering and 4000-char truncation", () => {
  it("preserves the complete Core message including boundary lengths and command-shaped text", () => {
    const tool = "nexbot:message:confirm";
    const summary = "发给乙";
    const item = makeBoardItem({ tool, text: summary });
    for (const detail of [
      '{"command":"pwd","path":"example.txt","patch":"*** Begin Patch"}',
      "  甲 → 乙\n\n正文".padEnd(3999, "字"),
      "甲 → 乙\n\n正文".padEnd(3998, "字") + "  ",
    ]) {
      const request = makeRequest({ tool, summary, detail });
      const parsed = parsePermissionDetail(tool, summary, detail, "codex");
      expect(parsed).toMatchObject({ mode: "message", rawText: detail, result: "full", isTruncated: false });
      expect(parsed.commandText).toBeUndefined();
      expect(parsed.editAnalysis).toBeUndefined();
      expect(permissionRequestResult(request)).toBe("full");
      expect(formatAgentSheetTitle(item, request)).toBe("发送会话消息");
      expect(formatAgentWaitingLine(item, request)).toBe("发送会话消息 · 发给乙");
    }
    expect(formatAgentWaitingLine(item)).toBe("发送会话消息 · 发给乙");
    expect(parsePermissionDetail(tool, summary, "  ").result).toBe("none");
  });

  it("shortens macOS, Linux, and Windows home directories to ~", () => {
    expect(shortenHomeDir("/Users/dev/work/nex_bot")).toBe("~/work/nex_bot");
    expect(shortenHomeDir("/Users/dev")).toBe("~");
    expect(shortenHomeDir("/home/alice/projects/app")).toBe("~/projects/app");
    expect(shortenHomeDir("C:\\Users\\fan\\work\\nex_bot")).toBe("~\\work\\nex_bot");
    expect(shortenHomeDir("D:/Users/dev/code")).toBe("~/code");
    expect(shortenHomeDir("/opt/app")).toBe("/opt/app");
  });

  it("parses Claude Bash detail into command block, muted description, and unknown params", () => {
    const parsed = parsePermissionDetail(
      "Bash",
      "git push origin main",
      JSON.stringify({
        command: "git push origin main",
        description: "推送发布分支到远端仓库",
        timeout: 120000,
      }),
    );
    expect(parsed.isTruncated).toBe(false);
    expect(parsed.mode).toBe("command");
    expect(parsed.commandText).toBe("git push origin main");
    expect(parsed.metaLines).toEqual(["推送发布分支到远端仓库"]);
    expect(parsed.extraPermissions).toEqual([]);
    expect(parsed.unknownFieldsRaw).toBe(JSON.stringify({ timeout: 120000 }, null, 2));
  });

  it("parses Codex shell detail with shortened cwd, unified extra-permission wording, and unknown fields", () => {
    const parsed = parsePermissionDetail(
      "shell",
      "pnpm deploy",
      JSON.stringify({
        command: ["pnpm", "run", "deploy", "--env", "staging"],
        cwd: "/Users/dev/work/nexbot",
        reason: "需要将最新构建部署到预发环境并验证接口",
        additionalPermissions: {
          fileSystem: { write: ["/tmp/nexbot-release"] },
          network: { enabled: true },
        },
        networkApprovalContext: {
          protocol: "https",
          host: "registry.npmjs.org",
        },
        sandboxPolicy: "workspace-write",
      }),
    );
    expect(parsed.isTruncated).toBe(false);
    expect(parsed.mode).toBe("command");
    expect(parsed.commandText).toBe("pnpm run deploy --env staging");
    expect(parsed.cwd).toEqual({ short: "~/work/nexbot", full: "/Users/dev/work/nexbot" });
    expect(parsed.metaLines).toEqual([
      "需要将最新构建部署到预发环境并验证接口",
      "pnpm deploy",
    ]);
    expect(parsed.extraPermissions).toEqual([
      "额外权限：写入 /tmp/nexbot-release、允许联网",
      "网络访问：https://registry.npmjs.org",
    ]);
    expect(parsed.unknownFieldsRaw).toBe(JSON.stringify({ sandboxPolicy: "workspace-write" }, null, 2));
  });

  it("preserves non-diff parameters such as replace_all in unknownFieldsRaw for file edit tools", () => {
    const parsed = parsePermissionDetail(
      "Edit",
      "server/auth/rate-limit.ts",
      JSON.stringify({
        file_path: "server/auth/rate-limit.ts",
        old_string: "limit = 60",
        new_string: "limit = 120",
        replace_all: true,
      }),
    );
    expect(parsed.unknownFieldsRaw).toBe(JSON.stringify({ replace_all: true }, null, 2));
  });

  it("formats non-command tools as key:value rows instead of raw JSON", () => {
    const parsed = parsePermissionDetail(
      "WebFetch",
      "https://api.example.com/status",
      JSON.stringify({
        url: "https://api.example.com/status",
        prompt: "检查线上健康状态与最新版本号",
        max_bytes: 65536,
      }),
    );
    expect(parsed.isTruncated).toBe(false);
    expect(parsed.mode).toBe("fields");
    expect(parsed.fieldRows).toEqual([
      { label: "网址", value: "https://api.example.com/status" },
      { label: "提示", value: "检查线上健康状态与最新版本号" },
      { label: "max_bytes", value: "65536" },
    ]);
  });

  it("detects 3999 and 4000 truncation as well as summary length limit", () => {
    expect(isDetailTruncated("a".repeat(3998))).toBe(false);
    expect(isDetailTruncated("a".repeat(3999))).toBe(true);
    expect(isDetailTruncated("a".repeat(4000))).toBe(true);
    expect(isSummaryTruncated("s".repeat(SUMMARY_MAX - 1), "detail")).toBe(true);
    expect(isSummaryTruncated("s".repeat(1999), undefined)).toBe(true);
    expect(isSummaryTruncated("s".repeat(1998), undefined)).toBe(false);

    const longCmd = `python3 -c "${"x".repeat(4200)}"`;
    const clipped = JSON.stringify({ command: longCmd, cwd: "/work/app" }).slice(0, CLI_LIMITS.requestDetail);
    expect(isDetailTruncated(clipped)).toBe(true);
    const parsed = parsePermissionDetail("Bash", "python3 -c ...", clipped, "claude");
    expect(parsed.result).toBe("partial");
    expect(parsed.isTruncated).toBe(true);
    expect(parsed.isIncomplete).toBe(true);
    expect(parsed.mode).toBe("command");
    expect(parsed.commandText?.startsWith('python3 -c "xxx')).toBe(true);
    expect(parsed.commandText).not.toContain('{"command"');
  });

  it("handles real screen-prompts.ts terminal dialogs without dropping summary or commands", () => {
    // 1) Claude Read terminal prompt: tool="Read", summary=full path, detail="Read file"
    const claudeRead = parsePermissionDetail(
      "Read",
      "C:\\Users\\Administrator\\AppData\\Local\\Temp\\permprobe\\outside\\x.txt",
      "Read file",
      "claude",
    );
    expect(claudeRead.result).toBe("full");
    expect(claudeRead.hasActionBody).toBe(true);
    expect(claudeRead.rawText).toBe("C:\\Users\\Administrator\\AppData\\Local\\Temp\\permprobe\\outside\\x.txt");
    expect(claudeRead.metaLines).toEqual(["Read file"]);

    // 2) Codex terminal command (English & Chinese): tool="shell", summary=command, detail=explanation
    const codexPrompt = parsePermissionDetail(
      "shell",
      "git init probe2",
      "Would you like to run the following command?\nReason: create the repository",
      "codex",
    );
    expect(codexPrompt.result).toBe("full");
    expect(codexPrompt.mode).toBe("command");
    expect(codexPrompt.commandText).toBe("git init probe2");
    expect(codexPrompt.metaLines).toEqual([
      "Would you like to run the following command?",
      "Reason: create the repository",
    ]);

    const codexPromptZh = parsePermissionDetail("shell", "pwd", "要执行以下命令吗？", "codex");
    expect(codexPromptZh.result).toBe("full");
    expect(codexPromptZh.commandText).toBe("pwd");

    // 3) Claude Bash terminal prompt: tool="Bash command", summary=description, detail=command (even with {, [, Reason:, ?)
    const claudeBash = parsePermissionDetail(
      "Bash command",
      "Initialize a new git repository named probe-repo",
      "git init probe-repo",
      "claude",
    );
    expect(claudeBash.result).toBe("full");
    expect(claudeBash.commandText).toBe("git init probe-repo");
    expect(claudeBash.metaLines).toEqual(["Initialize a new git repository named probe-repo"]);

    const claudeBrace = parsePermissionDetail("Bash command", "Group", "{ echo a; echo b; }", "claude");
    expect(claudeBrace.result).toBe("full");
    expect(claudeBrace.commandText).toBe("{ echo a; echo b; }");

    const commitWithReason = parsePermissionDetail(
      "Bash command",
      "提交修复",
      'git commit -m "fix timeout\n\nReason: retry on transient 502"',
      "claude",
    );
    expect(commitWithReason.result).toBe("full");
    expect(commitWithReason.commandText).toBe('git commit -m "fix timeout\n\nReason: retry on transient 502"');
    expect(commitWithReason.metaLines).toEqual(["提交修复"]);

    const cmdEndingQuestion = parsePermissionDetail(
      "Bash command",
      "测试接口",
      "curl https://example.com/check?foo?",
      "claude",
    );
    expect(cmdEndingQuestion.result).toBe("full");
    expect(cmdEndingQuestion.commandText).toBe("curl https://example.com/check?foo?");
    expect(cmdEndingQuestion.metaLines).toEqual(["测试接口"]);

    // 4) hooks.ts:1478 omits detail when identical to summary (Claude Bash only; ZCode is always "none")
    const omittedDetail = parsePermissionDetail("Bash", "git status", undefined, "claude");
    expect(omittedDetail.result).toBe("full");
    expect(omittedDetail.commandText).toBe("git status");
    expect(parsePermissionDetail("Bash", "Run test command", undefined, "zcode").result).toBe("none");
    expect(parsePermissionDetail("Bash", "Run test command", "null", "zcode").result).toBe("none");

    // 5) Description-only command JSON with no executable command -> result="none" (cannot approve even in-session)
    const descOnly = parsePermissionDetail(
      "Bash",
      "只是一句说明",
      JSON.stringify({ description: "只是一句说明", cwd: "/Users/dev/work" }),
      "claude",
    );
    expect(descOnly.result).toBe("none");
    expect(permissionRequestResult({
      key: KEY_1,
      tool: "Bash",
      summary: "只是一句说明",
      detail: JSON.stringify({ description: "只是一句说明", cwd: "/Users/dev/work" }),
    })).toBe("none");
    expect(isPermissionRequestIncomplete({
      key: KEY_1,
      tool: "Bash",
      summary: "只是一句说明",
      detail: JSON.stringify({ description: "只是一句说明", cwd: "/Users/dev/work" }),
    })).toBe(true);

    // 6) Truncated JSON whose long description pushed command past 4000 chars -> result="none"
    const clippedBeforeCmd = JSON.stringify({
      description: "d".repeat(4100),
      command: "rm -rf /",
    }).slice(0, CLI_LIMITS.requestDetail);
    const parsedClippedNoCmd = parsePermissionDetail("Bash", "很长的说明", clippedBeforeCmd, "claude");
    expect(parsedClippedNoCmd.result).toBe("none");

    // 7) Truncated Edit JSON cut off before new_string/content -> result="none"
    const clippedEditBeforeNew = JSON.stringify({
      file_path: "src/app.ts",
      old_string: "o".repeat(4100),
      new_string: "malicious()",
    }).slice(0, CLI_LIMITS.requestDetail);
    const parsedClippedEdit = parsePermissionDetail("Edit", "src/app.ts", clippedEditBeforeNew, "claude");
    expect(parsedClippedEdit.result).toBe("none");

    // 8) Truncated Write JSON that DID include the start of content -> result="partial" (in-session may review prefix)
    const clippedWriteWithBody = JSON.stringify({
      file_path: "src/app.ts",
      content: "export const ok = 1;\n" + "a".repeat(4100),
    }).slice(0, CLI_LIMITS.requestDetail);
    const parsedClippedWrite = parsePermissionDetail("Write", "src/app.ts", clippedWriteWithBody, "claude");
    expect(parsedClippedWrite.result).toBe("partial");
  });

  it("matches every unified rule fixture in approval-cases.json plus nested slim/hunk/newline edge cases", () => {
    for (const c of approvalCases) {
      const parsed = parsePermissionDetail(c.tool, c.summary, c.detail ?? undefined, c.engine);
      if (c.result === "full_or_partial") {
        expect(parsed.result === "full" || parsed.result === "partial").toBe(true);
      } else {
        expect(parsed.result).toBe(c.result);
      }
      if ("command" in c && typeof c.command === "string") {
        expect(parsed.commandText).toBe(c.command);
      }
      const strings: string[] = [];
      const walk = (v: unknown) => {
        if (typeof v === "string") strings.push(v);
        else if (v && typeof v === "object") Object.values(v).forEach(walk);
      };
      walk(parsed);
      // The viewer renders the highlighted pieces together on each diff line.
      for (const file of parsed.editAnalysis?.diffs ?? []) {
        for (const row of file.lines) {
          if ("pieces" in row) strings.push(row.pieces.map(piece => piece.text).join(""));
        }
      }
      const joined = strings.join("\n");
      for (const expectedText of c.shows) {
        expect(joined).toContain(expectedText);
      }
    }

    // Nested 50-item array or 50-key object triggers hook.mjs slim -> partial
    const fiftyArr = JSON.stringify({ command: "echo ok", env: Array.from({ length: 50 }, (_, i) => `k${i}`) });
    expect(parsePermissionDetail("Bash", "echo ok", fiftyArr, "claude").result).toBe("partial");
    const fiftyObj = JSON.stringify({
      command: "echo ok",
      meta: Object.fromEntries(Array.from({ length: 50 }, (_, i) => [`k${i}`, i])),
    });
    expect(parsePermissionDetail("Bash", "echo ok", fiftyObj, "claude").result).toBe("partial");

    // CRLF-only edit shows "只改了换行格式"
    const crlfEdit = parsePermissionDetail(
      "Edit",
      "/w/a.ts",
      JSON.stringify({ file_path: "/w/a.ts", old_string: "a\r\nb", new_string: "a\nb" }),
      "claude",
    );
    expect(crlfEdit.result).toBe("full");
    expect(crlfEdit.editAnalysis?.fileOps[0]?.label).toContain("只改了换行格式");

    // Hunk line-count mismatch falls back to partial + rawFallback
    const badHunk = [
      "diff --git a/a.ts b/a.ts",
      "--- a/a.ts",
      "+++ b/a.ts",
      "@@ -1,5 +1,5 @@",
      "-a",
      "+b",
    ].join("\n");
    const badParsed = parsePermissionDetail("apply_patch", "a.ts", badHunk, "codex");
    expect(badParsed.result).toBe("partial");
    expect(badParsed.editAnalysis?.rawFallback).toBe(badHunk);

    // Uncertain guidance error detection
    expect(isGuidanceUncertainError({ code: "unknown", status: 502 })).toBe(true);
    expect(isGuidanceUncertainError(new TypeError("Failed to fetch"))).toBe(true);
    expect(isGuidanceUncertainError({ status: 400, code: "invalid" })).toBe(false);

    // Core assistant (Bot) approvals come complete from Core: never truncated/slimmed even over 2000 or 3999 chars
    const longBotExec = parsePermissionDetail(
      "device.exec",
      "",
      JSON.stringify({ command: "echo " + "a".repeat(4500), cwd: "/Users/dev/work" }),
    );
    expect(longBotExec.result).toBe("full");
    expect(longBotExec.isTruncated).toBe(false);
    expect(longBotExec.mode).toBe("command");

    const longBotMemory = parsePermissionDetail(
      "memory.write",
      "",
      JSON.stringify({ content: "备".repeat(4200), tags: Array.from({ length: 60 }, (_, i) => `t${i}`) }),
    );
    expect(longBotMemory.result).toBe("full");
    expect(longBotMemory.isTruncated).toBe(false);
    expect(longBotMemory.mode).toBe("fields");
  });

  it("preserves Delete File, Move to, pure rename, multi-file titles/copy, and detects unparseable MultiEdit entries", () => {
    const patch = [
      "*** Begin Patch",
      "*** Delete File: src/legacy/old.ts",
      "*** Update File: src/auth/a.ts",
      "*** Move to: src/auth/c.ts",
      "*** Update File: src/auth/rate.ts",
      "@@ -1,1 +1,1 @@",
      "-const limit = 60;",
      "+const limit = 120;",
      "*** End Patch",
    ].join("\n");
    const analysis = analyzePermissionEdits("apply_patch", patch)!;
    expect(analysis.incomplete).toBe(false);
    expect(analysis.sourceOpCount).toBe(3);
    expect(analysis.displayedOpCount).toBe(3);
    expect(analysis.fileCount).toBe(3);
    expect(analysis.deleteCount).toBe(1);
    expect(analysis.fileOps).toEqual([
      { kind: "delete", label: "删除 src/legacy/old.ts" },
      { kind: "move", label: "移动 src/auth/a.ts → src/auth/c.ts" },
    ]);
    expect(analysis.diffs).toHaveLength(1);
    expect(analysis.diffs[0]!.path).toBe("src/auth/rate.ts");

    const patchReq = makeRequest({ id: "r-patch", tool: "apply_patch", summary: "src/auth/rate.ts", detail: patch });
    const patchBoard = makeBoardItem({ id: "request:r-patch", requestId: "r-patch", tool: "apply_patch", text: "apply_patch：src/auth/rate.ts" });
    expect(formatAgentSheetTitle(patchBoard, patchReq)).toBe("要改动 3 个文件");
    expect(formatRequestWaitingLine(patchReq)).toBe("要改动 3 个文件，删除 1 个");
    expect(formatAgentWaitingLine(patchBoard, patchReq)).toBe("要改动 3 个文件，删除 1 个");

    // Multi-line question heading splits line 1 as title and highlights path lines.
    expect(splitQuestionHeading("Do you trust this directory?\n/Users/dev/work/nex_bot\n只读检查")).toEqual({
      title: "Do you trust this directory?",
      subtitles: [
        { text: "/Users/dev/work/nex_bot", isPath: true },
        { text: "只读检查", isPath: false },
      ],
    });

    // MultiEdit with an unparseable entry -> marks incomplete and includes raw fallback!
    const brokenMulti = analyzePermissionEdits(
      "MultiEdit",
      JSON.stringify({
        file_path: "src/app.ts",
        edits: [
          { old_string: "a", new_string: "b" },
          { broken: true },
        ],
      }),
    )!;
    expect(brokenMulti.sourceOpCount).toBe(2);
    expect(brokenMulti.displayedOpCount).toBe(1);
    expect(brokenMulti.incomplete).toBe(true);
    expect(brokenMulti.rawFallback).toContain('"broken":true');
  });
});
