import { describe, expect, it } from "vitest";
import type { CliDeviceView, CliRequestView, CliSessionKey, CliSessionView } from "../../../shared/cli-agents";
import { BOARD_MAX_WAITING, type CliBoardWaitingItem } from "../../../shared/cli-board";
import type { RecordRow } from "../api";
import {
  botApprovalWaitingId,
  buildWaitingQueue,
  findWaitingItemForTarget,
  formatAgentSessionMeta,
  formatAgentSheetTitle,
  formatAgentWaitingLine,
  formatBotApprovalLine,
  formatRequestWaitingLine,
  formatWaitingCountBadge,
  formatWaitingRemainingLabel,
  resolvePinnedWaitingId,
  shouldFetchAgentWaiting,
  snoozeQueueItem,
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
    cwd: "/Users/fan/work/nex_bot",
    repoRoot: "/Users/fan/work/nex_bot",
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
    expect(formatAgentSheetTitle(editItem, editReq)).toBe("要修改这个文件");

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
    expect(formatAgentWaitingLine(errorItem)).toBe("出错了：端口被占用");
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

  it("matches notification targets to the oldest actionable waiting item", () => {
    const result = buildWaitingQueue({
      boardWaiting: [
        makeBoardItem({ id: "error:e1", kind: "error", sessionKey: KEY_2, requestId: undefined, requestKind: undefined, since: 100 }),
        makeBoardItem({ id: "request:r1", sessionKey: KEY_2, requestId: "r1", since: 200 }),
        makeBoardItem({ id: "request:r2", sessionKey: KEY_3, requestId: "r2", since: 300 }),
      ],
      approvals: [makeApproval({ id: "a1", bot_id: "bot-1", created_at: 400 })],
      bots: [{ id: "bot-1", name: "研究伙伴" }],
      snoozes: {},
      now: 5000,
    });

    expect(findWaitingItemForTarget(result.items, { kind: "cli", sessionKey: KEY_2 })?.id).toBe("request:r1");
    expect(findWaitingItemForTarget(result.items, { kind: "bot", botId: "bot-1" })?.id).toBe("approval:a1");
    expect(findWaitingItemForTarget(result.items, { kind: "bot", botId: "bot-none" })).toBeUndefined();
  });
});
