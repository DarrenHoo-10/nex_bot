import { randomBytes, randomUUID } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { CliAttentionView, CliRequestView, CliSessionKey, CliSessionView } from "../../../shared/cli-agents.ts";
import {
  BOARD_MAX_DISPATCHES,
  BOARD_MAX_RUNS,
  BOARD_MAX_WAITING,
  BOARD_NOTE_MAX,
  BOARD_RECENT_MS,
  type CliBoard,
  type CliBoardDispatchStatus,
  type CliBoardTaskStatus,
} from "../../../shared/cli-board.ts";
import type { CliTeamRunStatus } from "../../../shared/cli-team.ts";
import { ClientIdentity } from "../clients.ts";
import { createPersonalApp } from "../index.ts";
import { CoreStore, hash } from "../store.ts";
import { readBoard, type BoardWaitingSources } from "./board.ts";
import { readBotCollaborations } from "./bot-collaborations.ts";
import type { CliAgentHub } from "./hub.ts";
import { CliAgentRoutes } from "./routes.ts";

const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  for (const cleanup of cleanups.splice(0).reverse()) await cleanup();
});

const NOW = 1_800_000_000_000;
const LIMITS_JSON = JSON.stringify({ maxWorkers: 5, mailPerHour: 60, idlePauseHours: 24, circuitBreakerFailures: 3 });

function createStore(): CoreStore {
  const dir = mkdtempSync(path.join(os.tmpdir(), "nex-cli-board-"));
  cleanups.push(() => {
    if (path.dirname(dir) !== os.tmpdir() || !path.basename(dir).startsWith("nex-cli-board-")) throw new Error("Unsafe cleanup");
    rmSync(dir, { recursive: true, force: true });
  });
  const store = new CoreStore(dir, randomBytes(32), "synthetic-board-token");
  cleanups.push(() => store.close());
  return store;
}

function insertDispatch(
  store: CoreStore,
  input: {
    id: string;
    botId: string;
    sessionKey: string;
    title: string;
    status: CliBoardDispatchStatus;
    createdAt: number;
    updatedAt: number;
    reworkCount?: number;
    doneWhen?: unknown;
    question?: string | null;
  },
) {
  store.insert("bot_cli_dispatches", {
    id: input.id,
    bot_id: input.botId,
    session_key: input.sessionKey,
    title: input.title,
    done_when_json: JSON.stringify(input.doneWhen ?? []),
    status: input.status,
    rework_count: input.reworkCount ?? 0,
    after_turn: 1,
    sent_at: input.createdAt,
    question: input.question ?? null,
    created_at: input.createdAt,
    updated_at: input.updatedAt,
  });
}

function insertRun(
  store: CoreStore,
  input: {
    id: string;
    leadKey: string;
    title: string;
    status: CliTeamRunStatus;
    createdAt: number;
    updatedAt: number;
    finishedAt?: number | null;
    summary?: string | null;
  },
) {
  store.insert("cli_team_runs", {
    id: input.id,
    lead_key: input.leadKey,
    device_id: "dev-1",
    title: input.title,
    cwd: "/repo",
    limits_json: LIMITS_JSON,
    status: input.status,
    limit_hit: null,
    summary: input.summary ?? null,
    created_at: input.createdAt,
    updated_at: input.updatedAt,
    finished_at: input.finishedAt ?? null,
  });
}

function insertWorker(
  store: CoreStore,
  input: {
    id: string;
    runId: string;
    name: string;
    sessionKey?: string | null;
    role?: string | null;
    status?: "starting" | "active" | "stopped" | "failed";
    createdAt?: number;
  },
) {
  const ts = input.createdAt ?? NOW - 10_000;
  store.insert("cli_team_workers", {
    id: input.id,
    run_id: input.runId,
    name: input.name,
    engine: "claude",
    device_id: "dev-1",
    session_key: input.sessionKey ?? null,
    workbench_id: null,
    cwd: "/repo",
    base_ref: null,
    role: input.role ?? null,
    title: input.name,
    permissions: "full",
    model: null,
    effort: null,
    status: input.status ?? "active",
    created_at: ts,
    updated_at: ts,
  });
}

function insertTask(
  store: CoreStore,
  input: {
    id: string;
    runId: string;
    workerId?: string | null;
    role?: string | null;
    title: string;
    after?: string[];
    status: CliBoardTaskStatus;
    rounds?: number;
    result?: string | null;
    createdAt: number;
    updatedAt?: number;
  },
) {
  store.insert("cli_team_tasks", {
    id: input.id,
    run_id: input.runId,
    worker_id: input.workerId ?? null,
    role: input.role ?? null,
    title: input.title,
    spec: store.encrypt("task spec"),
    launch_json: null,
    after_json: JSON.stringify(input.after ?? []),
    status: input.status,
    rounds: input.rounds ?? 1,
    result: input.result ?? null,
    created_at: input.createdAt,
    updated_at: input.updatedAt ?? input.createdAt,
  });
}

describe("readBoard", () => {
  it("returns an empty board on a fresh store", () => {
    const store = createStore();
    expect(readBoard(store, NOW)).toEqual({ dispatches: [], runs: [], at: NOW });
  });

  it("orders dispatches by status group and updatedAt desc, enforces 24h cutoff, and limits question to needs_user", () => {
    const store = createStore();
    const botId = store.createBot("后端助手");

    insertDispatch(store, {
      id: "d-needs-old",
      botId,
      sessionKey: "dev-1:claude:s1",
      title: "旧待决定",
      status: "needs_user",
      doneWhen: ["补测试", 123],
      question: "要保留旧接口吗？",
      createdAt: NOW - 3 * BOARD_RECENT_MS,
      updatedAt: NOW - 2 * BOARD_RECENT_MS,
    });
    insertDispatch(store, {
      id: "d-needs-new",
      botId,
      sessionKey: "dev-1:claude:s2",
      title: "新待决定",
      status: "needs_user",
      doneWhen: ["验收通过"],
      question: "允许改表结构吗？",
      createdAt: NOW - 5_000,
      updatedAt: NOW - 1_000,
    });
    insertDispatch(store, {
      id: "d-review-1",
      botId,
      sessionKey: "dev-1:claude:s3",
      title: "待验收1",
      status: "reviewing",
      reworkCount: 1,
      question: "残留问题不应出现",
      createdAt: NOW - 2 * BOARD_RECENT_MS,
      updatedAt: NOW - 2 * BOARD_RECENT_MS,
    });
    insertDispatch(store, {
      id: "d-review-2",
      botId,
      sessionKey: "dev-1:claude:s4",
      title: "待验收2",
      status: "reviewing",
      createdAt: NOW - 10_000,
      updatedAt: NOW - 2_000,
    });
    insertDispatch(store, {
      id: "d-run-old",
      botId,
      sessionKey: "dev-1:claude:s5",
      title: "跨天运行中",
      status: "running",
      createdAt: NOW - 2 * BOARD_RECENT_MS,
      updatedAt: NOW - 2 * BOARD_RECENT_MS,
    });
    insertDispatch(store, {
      id: "d-acc-recent",
      botId,
      sessionKey: "dev-1:claude:s6",
      title: "刚验收",
      status: "accepted",
      createdAt: NOW - 20_000,
      updatedAt: NOW - 3_000,
    });
    insertDispatch(store, {
      id: "d-can-recent",
      botId,
      sessionKey: "dev-1:claude:s7",
      title: "刚取消",
      status: "cancelled",
      question: "被取代前的旧问题",
      createdAt: NOW - 20_000,
      updatedAt: NOW - 500,
    });
    insertDispatch(store, {
      id: "d-acc-edge",
      botId,
      sessionKey: "dev-1:claude:s8",
      title: "24h 边界",
      status: "accepted",
      createdAt: NOW - BOARD_RECENT_MS - 1000,
      updatedAt: NOW - BOARD_RECENT_MS,
    });
    insertDispatch(store, {
      id: "d-acc-expired",
      botId,
      sessionKey: "dev-1:claude:s9",
      title: "超时验收",
      status: "accepted",
      createdAt: NOW - BOARD_RECENT_MS - 5000,
      updatedAt: NOW - BOARD_RECENT_MS - 1,
    });
    insertDispatch(store, {
      id: "d-can-expired",
      botId,
      sessionKey: "dev-1:claude:s10",
      title: "超时取消",
      status: "cancelled",
      createdAt: NOW - BOARD_RECENT_MS - 5000,
      updatedAt: NOW - BOARD_RECENT_MS - 1,
    });

    const board = readBoard(store, NOW);
    expect(board.at).toBe(NOW);
    expect(board.dispatches.map((d) => d.id)).toEqual([
      "d-needs-new",
      "d-needs-old",
      "d-review-2",
      "d-review-1",
      "d-run-old",
      "d-can-recent",
      "d-acc-recent",
      "d-acc-edge",
    ]);

    const needsOld = board.dispatches.find((d) => d.id === "d-needs-old")!;
    expect(needsOld).toMatchObject({
      botId,
      botName: "后端助手",
      doneWhen: ["补测试"],
      question: "要保留旧接口吗？",
    });
    const review1 = board.dispatches.find((d) => d.id === "d-review-1")!;
    expect(review1.reworkCount).toBe(1);
    expect("question" in review1).toBe(false);
    const cancelled = board.dispatches.find((d) => d.id === "d-can-recent")!;
    expect("question" in cancelled).toBe(false);
  });

  it("caps dispatches at BOARD_MAX_DISPATCHES while keeping open dispatches first", () => {
    const store = createStore();
    const botId = store.createBot("派活助手");

    for (let i = 0; i < 10; i++) {
      insertDispatch(store, {
        id: `open-${i}`,
        botId,
        sessionKey: `dev-1:claude:open-${i}`,
        title: `进行中 ${i}`,
        status: "running",
        createdAt: NOW - 100_000 + i,
        updatedAt: NOW - 100_000 + i,
      });
    }
    for (let i = 0; i < BOARD_MAX_DISPATCHES + 15; i++) {
      insertDispatch(store, {
        id: `done-${i}`,
        botId,
        sessionKey: `dev-1:claude:done-${i}`,
        title: `已验收 ${i}`,
        status: "accepted",
        createdAt: NOW - 50_000 + i,
        updatedAt: NOW - 50_000 + i,
      });
    }

    const board = readBoard(store, NOW);
    expect(board.dispatches).toHaveLength(BOARD_MAX_DISPATCHES);
    expect(board.dispatches.slice(0, 10).map((d) => d.id)).toEqual(
      Array.from({ length: 10 }, (_, idx) => `open-${9 - idx}`),
    );
    expect(board.dispatches[10]?.id).toBe(`done-${BOARD_MAX_DISPATCHES + 14}`);
  });

  it("returns the latest checks and all explicit runs, excluding a prior overlapping run", () => {
    const store = createStore();
    const botId = store.createBot("检查助手");
    const sessionKey = "dev-1:claude:explicit";
    const checks = [
      { item: "git:clean", ok: true, detail: "" },
      { item: "git:pushed", ok: false, detail: "当前分支没有上游分支" },
      { item: "file:report", ok: null, detail: "设备离线，未检查" },
    ];
    const run = (id: string, at: number) => insertRun(store, {
      id, leadKey: sessionKey, title: id, status: "finished", createdAt: at, updatedAt: at, finishedAt: at,
    });
    run("unrelated", NOW);
    insertDispatch(store, {
      id: "d-explicit", botId, sessionKey, title: "交付", status: "running", createdAt: NOW - 10, updatedAt: NOW,
    });
    store.run("UPDATE bot_cli_dispatches SET checks_json=?,team_runs_json='[]' WHERE id='d-explicit'", JSON.stringify(checks));
    expect(readBoard(store, NOW).dispatches[0]?.teamRunId).toBeUndefined();
    run("first", NOW - 100);
    run("second", NOW - 200);
    insertTask(store, { id: "task-1", runId: "first", title: "交付", status: "succeeded", createdAt: NOW });
    const board = readBoard(store, NOW);
    expect(board.dispatches[0]).toMatchObject({ checks, teamRunIds: ["first", "second"], teamRunId: "second" });
    expect(board.runs.find((r) => r.id === "unrelated")).not.toHaveProperty("dispatchId");
    expect(board.runs.find((r) => r.id === "first")).toMatchObject({
      dispatchId: "d-explicit", tasks: [{ id: "task-1", runId: "first", dispatchId: "d-explicit" }],
    });
    expect(board.runs.find((r) => r.id === "second")?.dispatchId).toBe("d-explicit");

    // Reuse the same session at the same timestamp. Even if the first dispatch
    // ages off the board, its recent runs retain their own explicit parent.
    store.run("UPDATE bot_cli_dispatches SET status='accepted',updated_at=? WHERE id='d-explicit'", NOW - BOARD_RECENT_MS - 1);
    insertDispatch(store, {
      id: "d-next", botId, sessionKey, title: "交付", status: "running", createdAt: NOW, updatedAt: NOW,
    });
    store.run("UPDATE bot_cli_dispatches SET team_runs_json='[]' WHERE id='d-next'");
    run("third", NOW);
    const next = readBoard(store, NOW);
    expect(next.dispatches.map((d) => d.id)).toEqual(["d-next"]);
    expect(next.runs.find((r) => r.id === "first")?.tasks[0]?.dispatchId).toBe("d-explicit");
    expect(next.runs.find((r) => r.id === "third")?.dispatchId).toBe("d-next");
    insertDispatch(store, {
      id: "d-legacy", botId, sessionKey, title: "旧单", status: "accepted", createdAt: NOW - 500, updatedAt: NOW,
    });
    expect(readBoard(store, NOW).dispatches.find((d) => d.id === "d-legacy")?.teamRunId).toBe("unrelated");
  });

  it("uses the original lifetime overlap only for legacy rows without explicit links", () => {
    const store = createStore();
    const botId = store.createBot("协调助手");
    const leadA = "dev-1:claude:lead-a";
    const leadB = "dev-1:claude:lead-b";
    const leadC = "dev-1:claude:lead-c";

    insertDispatch(store, {
      id: "d-a",
      botId,
      sessionKey: leadA,
      title: "有多个协作",
      status: "running",
      createdAt: NOW - 10_000,
      updatedAt: NOW - 1_000,
    });
    insertDispatch(store, {
      id: "d-b",
      botId,
      sessionKey: leadB,
      title: "只有派活前协作",
      status: "running",
      createdAt: NOW - 10_000,
      updatedAt: NOW - 2_000,
    });
    insertDispatch(store, {
      id: "d-c",
      botId,
      sessionKey: leadC,
      title: "同毫秒发起",
      status: "running",
      createdAt: NOW - 10_000,
      updatedAt: NOW - 3_000,
    });

    insertRun(store, {
      id: "run-a-before",
      leadKey: leadA,
      title: "旧协作",
      status: "finished",
      createdAt: NOW - 20_000,
      updatedAt: NOW - 15_000,
      finishedAt: NOW - 15_000,
    });
    insertRun(store, {
      id: "run-a-first",
      leadKey: leadA,
      title: "派活后第一次协作",
      status: "finished",
      createdAt: NOW - 9_000,
      updatedAt: NOW - 8_000,
      finishedAt: NOW - 8_000,
    });
    insertRun(store, {
      id: "run-a-latest",
      leadKey: leadA,
      title: "派活后最新协作",
      status: "active",
      createdAt: NOW - 5_000,
      updatedAt: NOW - 1_000,
    });
    insertRun(store, {
      id: "run-b-before",
      leadKey: leadB,
      title: "B 派活前协作",
      status: "finished",
      createdAt: NOW - 10_001,
      updatedAt: NOW - 10_001,
      finishedAt: NOW - 10_001,
    });
    insertRun(store, {
      id: "run-c-exact",
      leadKey: leadC,
      title: "C 同时协作",
      status: "active",
      createdAt: NOW - 10_000,
      updatedAt: NOW - 5_000,
    });

    // A run already live when the dispatch opened still holds its result, so it links.
    const leadD = "dev-1:claude:lead-d";
    insertRun(store, {
      id: "run-d-live",
      leadKey: leadD,
      title: "D 派活前已开始",
      status: "active",
      createdAt: NOW - 12_000,
      updatedAt: NOW - 2_000,
    });
    insertDispatch(store, {
      id: "d-d",
      botId,
      sessionKey: leadD,
      title: "协作中派活",
      status: "reviewing",
      createdAt: NOW - 6_000,
      updatedAt: NOW - 4_000,
    });
    // A dispatch that ended before the run started does not link.
    const leadE = "dev-1:claude:lead-e";
    insertDispatch(store, {
      id: "d-e",
      botId,
      sessionKey: leadE,
      title: "早已取消",
      status: "cancelled",
      createdAt: NOW - 30_000,
      updatedAt: NOW - 20_000,
    });
    insertRun(store, {
      id: "run-e-after",
      leadKey: leadE,
      title: "E 取消后才开始",
      status: "active",
      createdAt: NOW - 10_000,
      updatedAt: NOW - 1_000,
    });

    // Simulate the rows that existed before migration 105 installed the insertion trigger.
    store.run("UPDATE bot_cli_dispatches SET team_runs_json=NULL");
    const board = readBoard(store, NOW);
    const byId = new Map(board.dispatches.map((d) => [d.id, d]));
    expect(byId.get("d-d")?.teamRunId).toBe("run-d-live");
    expect(board.runs.some((run) => run.dispatchId !== undefined)).toBe(false);
    expect(byId.get("d-e")?.teamRunId).toBeUndefined();
    expect(byId.get("d-a")?.teamRunId).toBe("run-a-latest");
    expect(byId.get("d-b")?.teamRunId).toBeUndefined();
    expect("teamRunId" in byId.get("d-b")!).toBe(false);
    expect(byId.get("d-c")?.teamRunId).toBe("run-c-exact");
  });

  it("excludes dispatches belonging to bots of other owners", () => {
    const store = createStore();
    const myBot = store.createBot("我的助手");

    const otherUser = "other-user";
    store.insert("users", { id: otherUser, display_name: "他人", status: "active", created_at: NOW });
    store.insert("memberships", { workspace_id: store.workspace, user_id: otherUser, status: "active", created_at: NOW });
    const otherUserBot = "bot-other-user";
    store.insert("bots", {
      id: otherUserBot,
      workspace_id: store.workspace,
      owner_user_id: otherUser,
      name: "他人助手",
      instructions: "",
      status: "active",
      created_at: NOW,
    });

    insertDispatch(store, { id: "d-mine", botId: myBot, sessionKey: "dev-1:claude:mine", title: "我的派活", status: "running", createdAt: NOW - 1000, updatedAt: NOW - 1000 });
    insertDispatch(store, { id: "d-other-user", botId: otherUserBot, sessionKey: "dev-1:claude:u2", title: "他人派活", status: "running", createdAt: NOW - 500, updatedAt: NOW - 500 });

    const beforeChanges = store.totalChanges;
    const board = readBoard(store, NOW);
    expect(board.dispatches.map((d) => d.id)).toEqual(["d-mine"]);
    expect(store.totalChanges).toBe(beforeChanges);
  });

  it("orders runs live-first, filters finished/cancelled by finishedAt (or updatedAt) within 24h, decrypts summary, and computes heldCount", () => {
    const store = createStore();

    insertRun(store, {
      id: "r-active-old",
      leadKey: "dev-1:claude:l1",
      title: "跨天进行中",
      status: "active",
      createdAt: NOW - 3 * BOARD_RECENT_MS,
      updatedAt: NOW - 2 * BOARD_RECENT_MS,
    });
    insertRun(store, {
      id: "r-paused-new",
      leadKey: "dev-1:claude:l2",
      title: "已暂停较新",
      status: "paused",
      createdAt: NOW - 50_000,
      updatedAt: NOW - 5_000,
    });
    insertRun(store, {
      id: "r-fin-ok",
      leadKey: "dev-1:claude:l3",
      title: "已完成有密文摘要",
      status: "finished",
      createdAt: NOW - 40_000,
      updatedAt: NOW - 2_000,
      finishedAt: NOW - 2_000,
      summary: store.encrypt("全部测试通过并完成交付"),
    });
    insertRun(store, {
      id: "r-fin-nofinished",
      leadKey: "dev-1:claude:l4",
      title: "无 finished_at 退回 updated_at",
      status: "finished",
      createdAt: NOW - 40_000,
      updatedAt: NOW - 1_000,
      finishedAt: null,
      summary: randomBytes(32).toString("base64"),
    });
    insertRun(store, {
      id: "r-can-edge",
      leadKey: "dev-1:claude:l5",
      title: "24h 边界取消",
      status: "cancelled",
      createdAt: NOW - BOARD_RECENT_MS - 1000,
      updatedAt: NOW - BOARD_RECENT_MS,
      finishedAt: NOW - BOARD_RECENT_MS,
    });
    insertRun(store, {
      id: "r-fin-old-finished-at",
      leadKey: "dev-1:claude:l6",
      title: "finished_at 超时但 updated_at 较新",
      status: "finished",
      createdAt: NOW - 2 * BOARD_RECENT_MS,
      updatedAt: NOW - 100,
      finishedAt: NOW - BOARD_RECENT_MS - 1,
    });
    insertRun(store, {
      id: "r-can-expired",
      leadKey: "dev-1:claude:l7",
      title: "超时取消",
      status: "cancelled",
      createdAt: NOW - 2 * BOARD_RECENT_MS,
      updatedAt: NOW - BOARD_RECENT_MS - 1,
      finishedAt: null,
    });

    // Two held mails + one delivered mail on r-active-old -> heldCount = 2 (matches team.ts runViewFromRow)
    for (const [seq, status] of [[1, "held"], [2, "held"], [3, "delivered"]] as const) {
      store.insert("cli_team_mail", {
        id: `mail-${seq}`,
        run_id: "r-active-old",
        seq,
        sender: "lead",
        recipient: "worker:w1",
        type: "task",
        subject: "sub",
        body: store.encrypt("body"),
        payload_json: null,
        status,
        hold_reason: status === "held" ? "timeout" : null,
        outbox_id: null,
        reply_to: null,
        created_at: NOW - 1000,
        delivered_at: null,
        read_at: null,
      });
    }

    const board = readBoard(store, NOW);
    expect(board.runs.map((r) => r.id)).toEqual([
      "r-paused-new",
      "r-active-old",
      "r-fin-nofinished",
      "r-fin-ok",
      "r-can-edge",
    ]);

    const byId = new Map(board.runs.map((r) => [r.id, r]));
    expect(byId.get("r-active-old")?.heldCount).toBe(2);
    expect("heldCount" in byId.get("r-paused-new")!).toBe(false);
    expect(byId.get("r-fin-ok")?.summary).toBe("全部测试通过并完成交付");
    expect(byId.get("r-fin-ok")?.finishedAt).toBe(NOW - 2_000);
    expect("summary" in byId.get("r-fin-nofinished")!).toBe(false);
    expect("finishedAt" in byId.get("r-fin-nofinished")!).toBe(false);
  });

  it("caps runs at BOARD_MAX_RUNS while keeping live runs ahead of ended runs", () => {
    const store = createStore();
    for (let i = 0; i < 5; i++) {
      insertRun(store, {
        id: `live-${i}`,
        leadKey: `dev-1:claude:live-${i}`,
        title: `进行中 ${i}`,
        status: i % 2 === 0 ? "active" : "paused",
        createdAt: NOW - 200_000 + i,
        updatedAt: NOW - 200_000 + i,
      });
    }
    for (let i = 0; i < BOARD_MAX_RUNS + 10; i++) {
      insertRun(store, {
        id: `ended-${i}`,
        leadKey: `dev-1:claude:ended-${i}`,
        title: `已结束 ${i}`,
        status: "finished",
        createdAt: NOW - 50_000 + i,
        updatedAt: NOW - 50_000 + i,
        finishedAt: NOW - 50_000 + i,
      });
    }

    const board = readBoard(store, NOW);
    expect(board.runs).toHaveLength(BOARD_MAX_RUNS);
    expect(board.runs.slice(0, 5).map((r) => r.id)).toEqual(["live-4", "live-3", "live-2", "live-1", "live-0"]);
    expect(board.runs[5]?.id).toBe(`ended-${BOARD_MAX_RUNS + 9}`);
  });

  it("populates tasks in creation order, resolves after dependencies, and formats succeeded/failed/blocked notes within BOARD_NOTE_MAX", () => {
    const store = createStore();
    insertRun(store, {
      id: "r-tasks",
      leadKey: "dev-1:claude:lead",
      title: "完整任务协作",
      status: "active",
      createdAt: NOW - 100_000,
      updatedAt: NOW - 1_000,
    });

    insertWorker(store, { id: "w1", runId: "r-tasks", name: "agy-1", sessionKey: "dev-1:agy:w1", role: "实现" });
    insertWorker(store, { id: "w2", runId: "r-tasks", name: "agy-2", sessionKey: "dev-1:agy:w2", role: "实现" });
    insertWorker(store, { id: "w3", runId: "r-tasks", name: "agy-3", sessionKey: "dev-1:agy:w3" });
    insertWorker(store, { id: "w4", runId: "r-tasks", name: "codex-1", sessionKey: "dev-1:codex:w4", role: "审查", status: "failed" });
    insertWorker(store, { id: "w5", runId: "r-tasks", name: "codex-2", sessionKey: null, status: "failed" });
    insertWorker(store, { id: "w6", runId: "r-tasks", name: "codex-3", sessionKey: "dev-1:codex:w6", status: "failed" });
    insertWorker(store, { id: "w7", runId: "r-tasks", name: "claude-1", sessionKey: null, status: "stopped" });
    insertWorker(store, { id: "w8", runId: "r-tasks", name: "claude-2", sessionKey: null, status: "stopped" });
    insertWorker(store, { id: "w9", runId: "r-tasks", name: "claude-3", sessionKey: null, status: "starting" });
    insertWorker(store, { id: "w10", runId: "r-tasks", name: "claude-4", sessionKey: "dev-1:claude:w10", status: "stopped" });
    insertWorker(store, { id: "w11", runId: "r-tasks", name: "claude-5", sessionKey: null, status: "stopped" });

    // 1. Succeeded with encrypted JSON brief
    insertTask(store, {
      id: "t1",
      runId: "r-tasks",
      workerId: "w1",
      role: "实现",
      title: "实现接口",
      status: "succeeded",
      rounds: 2,
      result: store.encrypt(JSON.stringify({ outcome: "succeeded", brief: "新增 GET /board 并补齐单测", summary: "fallback", body: "full body" })),
      createdAt: NOW - 11_000,
    });
    // 2. Succeeded with very long brief -> truncated cleanly to <= BOARD_NOTE_MAX (including surrogate pair boundary)
    const longBrief = `${"测".repeat(BOARD_NOTE_MAX - 2)}🚀超长结果内容`;
    insertTask(store, {
      id: "t2",
      runId: "r-tasks",
      workerId: "w2",
      title: "长结果任务",
      status: "succeeded",
      result: store.encrypt(JSON.stringify({ outcome: "succeeded", summary: longBrief, body: longBrief })),
      createdAt: NOW - 10_000,
    });
    // 3. Succeeded with invalid ciphertext -> note omitted
    insertTask(store, {
      id: "t3",
      runId: "r-tasks",
      workerId: "w3",
      title: "坏密文任务",
      status: "succeeded",
      result: randomBytes(32).toString("base64"),
      createdAt: NOW - 9_000,
    });
    // 4. Failed with worker-reported summary
    insertTask(store, {
      id: "t4",
      runId: "r-tasks",
      workerId: "w4",
      role: "审查",
      title: "数据库迁移",
      status: "failed",
      result: store.encrypt(JSON.stringify({ outcome: "failed", brief: "外键约束冲突导致迁移失败", summary: "外键约束冲突", body: "details" })),
      createdAt: NOW - 8_000,
    });
    // 5. Failed on launch with dispatch failures + cli_agent_ops error_code
    insertTask(store, {
      id: "t5",
      runId: "r-tasks",
      workerId: "w5",
      title: "启动失败任务",
      status: "failed",
      createdAt: NOW - 7_000,
    });
    store.insert("cli_agent_ops", {
      id: "op-fail-5",
      device_id: "dev-1",
      session_key: null,
      op: "start",
      args_json: "{}",
      status: "failed",
      error_code: "cli_missing",
      created_by: "team:r-tasks:lead",
      created_at: NOW - 7_000,
      finished_at: NOW - 6_900,
    });
    store.insert("cli_team_dispatches", {
      id: "td-5",
      task_id: "t5",
      worker_id: "w5",
      start_op_id: "op-fail-5",
      retry_of: null,
      failures: 2,
      status: "failed",
      nudged_turn: null,
      last_action_turn: null,
      created_at: NOW - 7_000,
      updated_at: NOW - 6_900,
      settled_at: NOW - 6_900,
    });
    // 6. Failed when live worker session stopped unexpectedly (failures=0, sessionKey!=null)
    insertTask(store, {
      id: "t6",
      runId: "r-tasks",
      workerId: "w6",
      title: "意外中断任务",
      status: "failed",
      createdAt: NOW - 6_000,
    });
    store.insert("cli_team_dispatches", {
      id: "td-6",
      task_id: "t6",
      worker_id: "w6",
      start_op_id: null,
      retry_of: null,
      failures: 0,
      status: "failed",
      nudged_turn: null,
      last_action_turn: null,
      created_at: NOW - 6_000,
      updated_at: NOW - 5_900,
      settled_at: NOW - 5_900,
    });
    // 7. Blocked directly by failed t4 (referenced by worker name as team.ts stores in after_json)
    insertTask(store, {
      id: "t7",
      runId: "r-tasks",
      workerId: "w7",
      title: "联调接口",
      after: ["codex-1"],
      status: "blocked",
      createdAt: NOW - 5_000,
    });
    // 8. Blocked transitively via t7 -> traces root failure t4
    insertTask(store, {
      id: "t8",
      runId: "r-tasks",
      workerId: "w8",
      title: "端到端验证",
      after: ["claude-1"],
      status: "blocked",
      createdAt: NOW - 4_000,
    });
    // 9. Waiting task referencing task ID directly -> no note, sessionKey null
    insertTask(store, {
      id: "t9",
      runId: "r-tasks",
      workerId: "w9",
      title: "收尾文档",
      after: ["t1"],
      status: "waiting",
      createdAt: NOW - 3_000,
    });
    // 10. Cancelled task -> no note
    insertTask(store, {
      id: "t10",
      runId: "r-tasks",
      workerId: "w10",
      title: "已取消前置",
      status: "cancelled",
      createdAt: NOW - 2_000,
    });
    // 11. Blocked by cancelled t10
    insertTask(store, {
      id: "t11",
      runId: "r-tasks",
      workerId: "w11",
      title: "受取消影响",
      after: ["claude-4"],
      status: "blocked",
      createdAt: NOW - 1_000,
    });

    const board = readBoard(store, NOW);
    expect(board.runs).toHaveLength(1);
    const tasks = board.runs[0]!.tasks;
    expect(tasks.map((t) => t.id)).toEqual(["t1", "t2", "t3", "t4", "t5", "t6", "t7", "t8", "t9", "t10", "t11"]);

    const byId = new Map(tasks.map((t) => [t.id, t]));
    expect(byId.get("t1")).toMatchObject({
      title: "实现接口",
      role: "实现",
      status: "succeeded",
      workerName: "agy-1",
      sessionKey: "dev-1:agy:w1",
      after: [],
      note: "新增 GET /board 并补齐单测",
      rounds: 2,
    });

    const t2Note = byId.get("t2")?.note ?? "";
    expect(t2Note.length).toBeLessThanOrEqual(BOARD_NOTE_MAX);
    expect(t2Note.endsWith("…")).toBe(true);
    // Ensure truncation did not split the surrogate pair of 🚀
    expect(t2Note.includes("\uD83D")).toBe(false);

    expect("note" in byId.get("t3")!).toBe(false);
    expect(byId.get("t4")?.note).toBe("外键约束冲突导致迁移失败");
    expect(byId.get("t5")?.note).toBe("启动失败（找不到所选运行工具，失败 2 次）");
    expect(byId.get("t5")?.sessionKey).toBeNull();
    expect(byId.get("t6")?.note).toBe("会话意外停止");

    expect(byId.get("t7")?.after).toEqual(["t4"]);
    expect(byId.get("t7")?.note).toBe("前置任务「数据库迁移」失败");
    expect(byId.get("t8")?.after).toEqual(["t7"]);
    expect(byId.get("t8")?.note).toBe("前置任务「数据库迁移」失败");

    expect(byId.get("t9")?.after).toEqual(["t1"]);
    expect(byId.get("t9")?.sessionKey).toBeNull();
    expect("note" in byId.get("t9")!).toBe(false);
    expect("note" in byId.get("t10")!).toBe(false);
    expect(byId.get("t11")?.after).toEqual(["t10"]);
    expect(byId.get("t11")?.note).toBe("前置任务「已取消前置」已取消");
  });

  it("aggregates waiting items from requests, decide dispatches, and unseen errors while filtering offline/hidden/archived/deleted sessions", () => {
    const store = createStore();
    const makeSession = (key: CliSessionKey, overrides: Partial<CliSessionView> = {}): CliSessionView => {
      const [deviceId, engine, nativeId] = key.split(":") as [string, CliSessionView["engine"], string];
      return {
        key,
        deviceId,
        engine,
        nativeId,
        configDir: "/cfg",
        cwd: "/repo",
        title: `会话 ${nativeId}`,
        state: "idle",
        lastActivityAt: NOW - 1_000,
        hidden: false,
        online: true,
        ...overrides,
      };
    };

    const kPerm: CliSessionKey = "dev-1:claude:perm";
    const kSingleQ: CliSessionKey = "dev-1:claude:single-q";
    const kMultiQ: CliSessionKey = "dev-1:claude:multi-q";
    const kSecret: CliSessionKey = "dev-1:claude:secret";
    const kBareWait: CliSessionKey = "dev-1:codex:bare-wait";
    const kDecide: CliSessionKey = "dev-1:claude:decide";
    const kError: CliSessionKey = "dev-1:agy:error";
    const kOffline: CliSessionKey = "dev-2:claude:offline";
    const kHidden: CliSessionKey = "dev-1:claude:hidden";
    const kNativeArchived: CliSessionKey = "dev-1:claude:native-archived";
    const kWbArchived: CliSessionKey = "dev-1:claude:wb-archived";
    const kWbDeleted: CliSessionKey = "dev-1:claude:wb-deleted";
    const kLeadHeld: CliSessionKey = "dev-1:claude:lead-held";

    // Workbench rename on kPerm, archived on kWbArchived, soft-deleted on kWbDeleted.
    store.insert("cli_agent_workbench", {
      id: "wb-perm",
      session_key: kPerm,
      device_id: "dev-1",
      engine: "claude",
      cwd: "/repo",
      parent_id: null,
      kind: "main",
      title: "生产发布脚本",
      archived: 0,
      deleted_at: null,
      version: 1,
      created_at: NOW - 10_000,
      updated_at: NOW - 5_000,
    });
    store.insert("cli_agent_workbench", {
      id: "wb-arch",
      session_key: kWbArchived,
      device_id: "dev-1",
      engine: "claude",
      cwd: "/repo",
      parent_id: null,
      kind: "main",
      title: "已归档",
      archived: 1,
      deleted_at: null,
      version: 1,
      created_at: NOW - 10_000,
      updated_at: NOW - 5_000,
    });
    store.insert("cli_agent_workbench", {
      id: "wb-del",
      session_key: kWbDeleted,
      device_id: "dev-1",
      engine: "claude",
      cwd: "/repo",
      parent_id: null,
      kind: "main",
      title: "已删除",
      archived: 0,
      deleted_at: NOW - 2_000,
      version: 1,
      created_at: NOW - 10_000,
      updated_at: NOW - 2_000,
    });

    const sessions: CliSessionView[] = [
      makeSession(kPerm, { state: "waiting" }),
      makeSession(kSingleQ, { state: "waiting" }),
      makeSession(kMultiQ, { state: "waiting" }),
      makeSession(kSecret, { state: "waiting" }),
      makeSession(kBareWait, { state: "waiting", waitingFor: "等待终端输入确认" }),
      makeSession(kDecide, { state: "idle" }),
      makeSession(kError, { state: "idle" }),
      makeSession(kOffline, { online: false, state: "waiting" }),
      makeSession(kHidden, { hidden: true, state: "waiting" }),
      makeSession(kNativeArchived, { archived: true, state: "waiting" }),
      makeSession(kWbArchived, { state: "waiting" }),
      makeSession(kWbDeleted, { state: "waiting" }),
      makeSession(kLeadHeld, { state: "waiting" }),
    ];

    const requests: CliRequestView[] = [
      {
        id: "req-perm",
        key: kPerm,
        kind: "permission",
        tool: "Bash",
        summary: "git push origin main",
        createdAt: NOW - 1_000,
        expiresAt: NOW + 60_000,
      },
      {
        id: "req-expired",
        key: kPerm,
        kind: "permission",
        tool: "Bash",
        summary: "stale command",
        createdAt: NOW - 2_000,
        expiresAt: NOW - 1,
      },
      {
        id: "req-single-q",
        key: kSingleQ,
        kind: "question",
        tool: "AskUserQuestion",
        summary: "选择部署方式",
        questions: [{
          question: "选择哪个环境部署？",
          options: [{ label: "灰度" }, { label: "生产" }],
        }],
        createdAt: NOW - 2_000,
        expiresAt: NOW + 60_000,
      },
      {
        id: "req-multi-q",
        key: kMultiQ,
        kind: "question",
        tool: "AskUserQuestion",
        summary: "多个配置问题",
        questions: [
          { question: "要启用哪些特性？", options: [{ label: "缓存" }, { label: "压缩" }], multiSelect: true },
          { question: "超时时间？", options: [{ label: "30s" }] },
        ],
        createdAt: NOW - 3_000,
        expiresAt: NOW + 60_000,
      },
      {
        id: "req-secret",
        key: kSecret,
        kind: "secret-fill",
        tool: "nexbot:secret:fill",
        summary: "需要填写 NPM_TOKEN",
        createdAt: NOW - 4_000,
        expiresAt: NOW + 60_000,
      },
      {
        id: "req-offline",
        key: kOffline,
        kind: "permission",
        tool: "Bash",
        summary: "ls",
        createdAt: NOW - 500,
        expiresAt: NOW + 60_000,
      },
      {
        id: "req-wb-archived",
        key: kWbArchived,
        kind: "permission",
        tool: "Bash",
        summary: "ls",
        createdAt: NOW - 500,
        expiresAt: NOW + 60_000,
      },
    ];

    const attentionViews: CliAttentionView[] = [
      { key: kPerm, phase: "needs_you", rank: 10, counted: true, since: NOW - 1_500 },
      { key: kBareWait, phase: "needs_you", rank: 10, counted: true, since: NOW - 5_000 },
      {
        key: kDecide,
        phase: "decide",
        rank: 11,
        counted: true,
        since: NOW - 6_000,
        dispatch: { id: "d-decide-1", botId: "b1", title: "重构权限", status: "needs_user", reworkCount: 0, question: "是否兼容旧 token？", doneWhen: [] },
      },
      { key: kError, phase: "error", rank: 0, counted: true, since: NOW - 7_000, error: "API usage limit reached" },
      { key: kOffline, phase: "error", rank: 0, counted: true, since: NOW - 100, error: "offline error" },
      { key: kWbDeleted, phase: "error", rank: 0, counted: true, since: NOW - 100, error: "deleted error" },
      { key: kLeadHeld, phase: "needs_you", rank: 10, counted: true, since: NOW - 100 },
    ];

    const sources: BoardWaitingSources = {
      hub: {
        visibleSessions: () => sessions,
        requests: (_, options) => options?.includeHidden
          ? [...requests, { ...requests[0]!, id: "held", key: kLeadHeld }]
          : requests,
      },
      attention: {
        snapshot: () => ({ sessions: attentionViews, needsYou: attentionViews.length, unread: 0 }),
      },
    };

    const board = readBoard(store, NOW, sources);
    expect(board.waiting?.map((item) => item.id)).toEqual([
      "request:req-perm",
      "request:req-single-q",
      "request:req-multi-q",
      "request:req-secret",
      `waiting:${kBareWait}`,
      "decide:d-decide-1",
      `error:${kError}`,
    ]);

    const byId = new Map(board.waiting!.map((item) => [item.id, item]));
    expect(byId.get("request:req-perm")).toMatchObject({
      sessionKey: kPerm,
      sessionTitle: "生产发布脚本",
      kind: "request",
      requestId: "req-perm",
      requestKind: "permission",
      tool: "Bash",
      text: "Bash：git push origin main",
      since: NOW - 1_000,
    });
    expect(byId.get("request:req-single-q")).toMatchObject({
      kind: "request",
      requestKind: "question",
      question: "选择哪个环境部署？",
      options: ["灰度", "生产"],
      singleChoice: true,
      text: "选择哪个环境部署？",
    });
    expect(byId.get("request:req-multi-q")).toMatchObject({
      kind: "request",
      requestKind: "question",
      question: "要启用哪些特性？",
      options: ["缓存", "压缩"],
      text: "要启用哪些特性？",
    });
    expect(byId.get("request:req-multi-q")?.singleChoice).toBeUndefined();
    expect(byId.get("request:req-secret")).toMatchObject({
      kind: "request",
      requestKind: "secret-fill",
      text: "需要填写 NPM_TOKEN",
    });
    expect(byId.get(`waiting:${kBareWait}`)).toMatchObject({
      kind: "request",
      text: "等待终端输入确认",
      since: NOW - 5_000,
    });
    expect(byId.get("decide:d-decide-1")).toMatchObject({
      kind: "decide",
      dispatchId: "d-decide-1",
      text: "是否兼容旧 token？",
      since: NOW - 6_000,
    });
    expect(byId.get(`error:${kError}`)).toMatchObject({
      kind: "error",
      text: "模型服务额度不足，请检查账户余额或更换模型。",
      since: NOW - 7_000,
    });
  });

  it("sorts waiting items by since descending and caps at BOARD_MAX_WAITING", () => {
    const store = createStore();
    const total = BOARD_MAX_WAITING + 8;
    const sessions: CliSessionView[] = Array.from({ length: total }, (_, idx) => ({
      key: `dev-1:claude:s-${idx}` as CliSessionKey,
      deviceId: "dev-1",
      engine: "claude",
      nativeId: `s-${idx}`,
      configDir: "/cfg",
      cwd: "/repo",
      title: `会话 ${idx}`,
      state: "idle",
      lastActivityAt: NOW - idx * 100,
      hidden: false,
      online: true,
    }));
    const attentionViews: CliAttentionView[] = sessions.map((s, idx) => ({
      key: s.key,
      phase: "error",
      rank: 0,
      counted: true,
      since: NOW - (total - idx) * 1_000,
      error: `错误 ${idx}`,
    }));

    const board = readBoard(store, NOW, {
      hub: { visibleSessions: () => sessions, requests: () => [] },
      attention: { snapshot: () => ({ sessions: attentionViews, needsYou: total, unread: 0 }) },
    });

    expect(board.waiting).toHaveLength(BOARD_MAX_WAITING);
    expect(board.waiting![0]?.id).toBe(`error:dev-1:claude:s-${total - 1}`);
    expect(board.waiting![BOARD_MAX_WAITING - 1]?.id).toBe(`error:dev-1:claude:s-${total - BOARD_MAX_WAITING}`);
  });
});

describe("Bot collaborations", () => {
  it("keeps every open dispatch, merges only explicit runs and hides stale or held cards", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nex-collaboration-"));
    cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
    const app = await createPersonalApp({
      dir, key: randomBytes(32), token: randomUUID(), identity: false, memoryRuntime: false,
      hostDevice: false, listen: false, serviceOrigin: "http://127.0.0.1:8080",
    });
    cleanups.push(() => app.close());
    const { store, cliHub: hub, cliTeams: teams } = app;
    const botId = store.createBot("派活");
    const leadKey = "dev-1:claude:lead", writer = "dev-1:claude:new", review = "dev-1:claude:review";
    const read = () => readBotCollaborations(store, hub, teams, botId, NOW).collaborations;
    const stamp = { createdAt: NOW, updatedAt: NOW };
    insertDispatch(store, { ...stamp, id: "old", botId, title: "无显式关联", sessionKey: leadKey, status: "accepted" });
    insertRun(store, { ...stamp, id: "overlap", leadKey, title: "旧协作", status: "finished" });
    insertWorker(store, { runId: "overlap", id: "stranger", name: "stranger" });
    // Other Bots' open work is included for the contact list; their finished work never pushes out this Bot's.
    const other = store.createBot("别的助手");
    for (let i = 0; i < 25; i++) insertDispatch(store, { createdAt: NOW, updatedAt: NOW + 1, id: `other-${i}`, botId: other, title: "其他", sessionKey: leadKey, status: "accepted" });
    insertDispatch(store, { ...stamp, id: "other-open", botId: other, title: "其他", sessionKey: "dev-1:claude:other", status: "running" });
    expect(read().map(item => item.id)).toEqual(["other-open", "old"]);
    store.run("DELETE FROM bot_cli_dispatches WHERE bot_id=?", other);
    insertDispatch(store, { ...stamp, id: "open", botId, title: "修复导航", sessionKey: leadKey, status: "running" });
    insertRun(store, { ...stamp, id: "run1", leadKey, title: "第一轮", status: "finished" });
    insertWorker(store, { runId: "run1", id: "z", name: "writer", role: "实现" });
    insertWorker(store, { runId: "run1", id: "a", name: "test", role: "验证", status: "failed" });
    insertWorker(store, { runId: "run1", id: "unused", name: "unused", status: "stopped" });
    store.run("UPDATE bot_cli_dispatches SET rework_count=1 WHERE id='open'");
    insertRun(store, { ...stamp, id: "run2", leadKey, title: "返工", status: "active" });
    insertWorker(store, { runId: "run2", id: "new", name: "writer", role: "实现", sessionKey: writer });
    insertWorker(store, { runId: "run2", id: "review", name: "review", role: "审查", sessionKey: review });
    insertTask(store, {
      ...stamp, runId: "run2", id: "review-task", workerId: "review", status: "succeeded", rounds: 3, title: "复审",
      result: store.encrypt(JSON.stringify({ brief: "**已复审** /repo/ui.ts\n`git diff`\n" + "好".repeat(100), findings: [{}, {}] })),
    });
    const stats = JSON.stringify({ files: 3, added: 11, removed: 2 });
    store.run("UPDATE cli_team_workers SET git_changes_json=?", stats);
    const git = vi.spyOn(hub, "git");
    const items = vi.spyOn(hub, "items");
    const [open, old] = read();
    expect(old.members).toHaveLength(1);
    expect(open.members.map(m => m.name)).toEqual(["lead", "writer", "test", "review"]);
    expect(open.members[1].sessionKey).toBe(writer);
    expect(open.members[2].status).toBe("failed");
    expect(open.members[3]).toMatchObject({ round: 3, findings: 2, status: "reported" });
    expect(open.members[3].activity).toBe("已复审");
    const summary = (brief: string) => {
      store.run("UPDATE cli_team_tasks SET result=? WHERE id='review-task'", store.encrypt(JSON.stringify({ brief })));
      return read()[0].members[3].activity;
    };
    expect(summary("`code`。 ，无新增依赖。导出 `fn`，满足条件！已通过复审。另有建议")).toBe("已通过复审");
    expect(summary("只剩 `fn`。检查，，遇到问题？/repo/ui.ts")).toBe("review");
    expect(open.changes).toEqual({ files: 3, additions: 11, deletions: 2 });
    for (const [id, worker, start] of [["first", "z", 1], ["parallel", "a", 2]] as const) {
      insertTask(store, { ...stamp, runId: "run1", id, workerId: worker, status: "succeeded", title: "跟进", rounds: 1 });
      store.insert("cli_team_dispatches", { id, worker_id: worker, task_id: id, status: "reported", created_at: NOW + start,
        updated_at: NOW + 3, settled_at: NOW + 3 });
    }
    expect(read()[0].steps).toMatchObject([{ id: "first", label: "写好了" }, { id: "parallel", parallel: true, label: "做完了" }]);
    expect(git).not.toHaveBeenCalled();
    expect(items).not.toHaveBeenCalled();
    expect(() => teams.assertBotTeam("dev-1", "claude", [], writer)).toThrow("工人");
    vi.spyOn(hub, "sessionsByKey").mockReturnValue([leadKey, writer, review].map(key => ({
      key, state: key === review ? "running" : "waiting", online: true,
    } as CliSessionView)));
    const req = (id: string, key: CliSessionKey, order: number): CliRequestView => ({
      id, key, createdAt: NOW + order, expiresAt: NOW + 100, kind: "permission", tool: "shell", summary: "请确认",
    });
    const visible = [req("lead", leadKey, -1), req("review", review, -2), { ...req("expired", writer, -5), expiresAt: NOW }];
    vi.spyOn(hub, "requests").mockImplementation((_, options) => options?.includeHidden ? [...visible, req("held", writer, -3)] : visible);
    const [next, history] = read();
    expect(next.requests.map(r => r.id)).toEqual(["review", "lead"]);
    expect(next.members[1].status).not.toBe("waiting");
    expect(history.requests).toEqual([]);
    for (let i = 0; i < 22; i++) {
      insertDispatch(store, { ...stamp, id: "done" + i, sessionKey: leadKey, botId, title: "已结束", status: "cancelled", updatedAt: NOW + i + 1 });
      insertDispatch(store, { ...stamp, id: "solo" + i, sessionKey: "dev-1:claude:s" + i, botId, title: "单人", status: "running" });
    }
    insertDispatch(store, { ...stamp, id: "other", sessionKey: "dev-1:agy:a", botId: store.createBot("其他"), title: "其他", status: "running" });
    const list = read();
    // 22 solo + "open" + another Bot's open dispatch, then this Bot's 20 newest ended ones.
    expect(list).toHaveLength(44);
    expect(list.slice(0, 24).every(d => d.endedAt === null)).toBe(true);
    expect(list.at(-1)?.id).toBe("done2");
  });
});

describe("GET /api/cli-agents/board route", () => {
  it("handles owner 200, non-owner 403, and ignores POST in CliAgentRoutes", async () => {
    const store = createStore();
    const botId = store.createBot("路由助手");
    insertDispatch(store, {
      id: "d-route",
      botId,
      sessionKey: "dev-1:claude:s1",
      title: "检查总览",
      status: "running",
      createdAt: Date.now() - 1000,
      updatedAt: Date.now() - 500,
    });
    const routes = new CliAgentRoutes({} as CliAgentHub, store);

    const denied = await routes.handle({
      method: "GET",
      pathname: "/api/cli-agents/board",
      search: new URLSearchParams(),
      sessionId: "member-session",
      owner: false,
    });
    expect(denied?.status).toBe(403);

    const ok = await routes.handle({
      method: "GET",
      pathname: "/api/cli-agents/board",
      search: new URLSearchParams(),
      sessionId: "owner-session",
      owner: true,
    });
    expect(ok?.status).toBe(200);
    const body = ok?.body as CliBoard;
    expect(body.dispatches).toHaveLength(1);
    expect(body.dispatches[0]?.id).toBe("d-route");
    expect(typeof body.at).toBe("number");

    const post = await routes.handle({
      method: "POST",
      pathname: "/api/cli-agents/board",
      search: new URLSearchParams(),
      sessionId: "owner-session",
      owner: true,
    });
    expect(post).toBeNull();
  });

  it("enforces 200 for owner, 403 for non-owner member, and 401 when unauthenticated over HTTP", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nex-cli-board-http-"));
    cleanups.push(() => {
      if (path.dirname(dir) !== os.tmpdir() || !path.basename(dir).startsWith("nex-cli-board-http-")) throw new Error("Unsafe cleanup");
      rmSync(dir, { recursive: true, force: true });
    });
    const ownerToken = "synthetic-board-owner";
    const app = await createPersonalApp({
      dir,
      key: randomBytes(32),
      token: ownerToken,
      identity: false,
      memoryRuntime: false,
      hostDevice: false,
      cliAgents: { graceMs: 0 },
    });
    cleanups.push(() => app.close());
    clearInterval(app.runtime.memory.personal.timer);
    app.cliSupervisor.close();

    const botId = app.store.createBot("HTTP 助手");
    const ts = Date.now();
    insertDispatch(app.store, {
      id: "d-http",
      botId,
      sessionKey: "dev-1:claude:http-s1",
      title: "HTTP 派活",
      status: "needs_user",
      question: "继续部署吗？",
      createdAt: ts - 2000,
      updatedAt: ts - 1000,
    });

    // Owner -> 200
    const ownerRes = await fetch(`${app.origin}/api/cli-agents/board`, {
      headers: { Authorization: `Bearer ${ownerToken}` },
    });
    expect(ownerRes.status).toBe(200);
    const board = (await ownerRes.json()) as CliBoard;
    expect(board.dispatches).toHaveLength(1);
    expect(board.dispatches[0]).toMatchObject({
      id: "d-http",
      botName: "HTTP 助手",
      checks: [],
      status: "needs_user",
      question: "继续部署吗？",
    });

    // Unauthenticated -> 401
    const unauthRes = await fetch(`${app.origin}/api/cli-agents/board`);
    expect(unauthRes.status).toBe(401);
    expect((await fetch(`${app.origin}/api/bots/collaborations`)).status).toBe(401);

    // Non-owner member -> 403
    const other = randomUUID();
    app.store.insert("users", { id: other, display_name: "普通成员", status: "active", created_at: ts });
    app.store.insert("memberships", { workspace_id: app.store.workspace, user_id: other, status: "active", created_at: ts });
    const memberToken = "synthetic-board-member";
    app.store.insert("user_sessions", {
      id: randomUUID(),
      workspace_id: app.store.workspace,
      user_id: other,
      token_hash: hash(memberToken),
      protocol: "local",
      revocation_mode: "local",
      created_at: ts,
      expires_at: ts + 60_000,
    });
    const memberSession = app.store.get("SELECT * FROM user_sessions WHERE token_hash=?", hash(memberToken))!;
    const originalAuth = ClientIdentity.prototype.authenticate;
    const spy = vi.spyOn(ClientIdentity.prototype, "authenticate").mockImplementation(function (this: ClientIdentity, token: string) {
      if (token === memberToken) return memberSession;
      return originalAuth.call(this, token);
    });
    try {
      const memberRes = await fetch(`${app.origin}/api/cli-agents/board`, {
        headers: { Authorization: `Bearer ${memberToken}` },
      });
      expect(memberRes.status).toBe(403);
      const collaborations = await fetch(`${app.origin}/api/bots/collaborations`, {
        headers: { Authorization: `Bearer ${memberToken}` },
      });
      expect(collaborations.status).toBe(403);
      const accept = await fetch(`${app.origin}/api/bots/dispatches/accept`, {
        method: "POST", headers: { Authorization: `Bearer ${memberToken}`, "Content-Type": "application/json" },
        body: JSON.stringify({ id: "d-http" }),
      });
      expect(accept.status).toBe(403);
      expect(app.store.get("SELECT status FROM bot_cli_dispatches WHERE id='d-http'")?.status).toBe("needs_user");
    } finally {
      spy.mockRestore();
    }
  });
});
