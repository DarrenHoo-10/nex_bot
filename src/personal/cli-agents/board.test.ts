import { afterEach, describe, expect, it, vi } from "vitest";
import {
  BOARD_MAX_DISPATCHES,
  BOARD_MAX_RUNS,
  BOARD_MAX_WAITING,
  BOARD_NOTE_MAX,
  type CliBoard,
  type CliBoardDispatch,
  type CliBoardRun,
  type CliBoardTask,
  type CliBoardWaitingItem,
} from "../../../shared/cli-board";
import { fetchBoard } from "./api";
import {
  BOARD_SNOOZE_MS,
  BOARD_TASK_STATUSES,
  BOARD_WAITING_SNOOZE_KEY,
  dispatchByTeamRun,
  formatRelativeTime,
  formatWaitingDependencies,
  isWaitingSnoozed,
  openActivityCount,
  parseBoard,
  runActivity,
  readWaitingSnoozes,
  resolveTaskDependencies,
  snoozeWaitingItem,
  splitBoard,
  teamRunForDispatch,
  visibleWaitingItems,
  waitingKindLabel,
  waitingSnoozeStorageKey,
  writeWaitingSnoozes,
} from "./board";

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const KEY_A = "dev1:claude:sess-a" as const;
const KEY_B = "dev1:codex:sess-b" as const;
const KEY_C = "dev1:agy:sess-c" as const;

function makeDispatch(overrides: Partial<CliBoardDispatch> = {}): CliBoardDispatch {
  return {
    id: "d-1",
    botId: "bot-main",
    botName: "主理人",
    sessionKey: KEY_A,
    title: "重构任务总览",
    status: "running",
    reworkCount: 0,
    doneWhen: ["单测通过", "类型检查通过"],
    checks: [],
    createdAt: 1_000_000,
    updatedAt: 1_060_000,
    ...overrides,
  };
}

function makeTask(overrides: Partial<CliBoardTask> = {}): CliBoardTask {
  return {
    id: "t-1",
    title: "实现数据层",
    role: "后端",
    status: "running",
    workerName: "codex-1",
    sessionKey: KEY_B,
    after: [],
    rounds: 1,
    updatedAt: 1_050_000,
    ...overrides,
  };
}

function makeRun(overrides: Partial<CliBoardRun> = {}): CliBoardRun {
  return {
    id: "run-1",
    leadKey: KEY_A,
    title: "任务总览联调",
    status: "active",
    tasks: [makeTask()],
    createdAt: 1_000_000,
    updatedAt: 1_060_000,
    ...overrides,
  };
}

function makeWaiting(overrides: Partial<CliBoardWaitingItem> = {}): CliBoardWaitingItem {
  return {
    id: "request:req-1",
    sessionKey: KEY_A,
    sessionTitle: "发布脚本",
    kind: "request",
    text: "Bash：git push",
    since: 1_050_000,
    requestId: "req-1",
    requestKind: "permission",
    tool: "Bash",
    ...overrides,
  };
}

describe("parseBoard", () => {
  it("parses valid dispatches, runs, tasks and optional fields", () => {
    const raw = {
      at: 2_000_000,
      dispatches: [
        makeDispatch({
          status: "needs_user",
          reworkCount: 1,
          question: "是否保留旧路由？",
          teamRunId: "run-1",
        }),
      ],
      runs: [
        makeRun({
          status: "finished",
          summary: "全部完成",
          heldCount: 2,
          finishedAt: 1_900_000,
          tasks: [
            makeTask({ id: "t-1", status: "succeeded", note: "完成解析" }),
            makeTask({ id: "t-2", title: "前端渲染", status: "waiting", sessionKey: null, after: ["t-1"], workerName: undefined }),
          ],
        }),
      ],
    };

    const parsed = parseBoard(raw);
    expect(parsed.at).toBe(2_000_000);
    expect(parsed.dispatches).toHaveLength(1);
    expect(parsed.dispatches[0]).toMatchObject({
      id: "d-1",
      status: "needs_user",
      reworkCount: 1,
      question: "是否保留旧路由？",
      teamRunId: "run-1",
    });
    expect(parsed.runs).toHaveLength(1);
    expect(parsed.runs[0]).toMatchObject({
      id: "run-1",
      status: "finished",
      summary: "全部完成",
      heldCount: 2,
      finishedAt: 1_900_000,
    });
    expect(parsed.runs[0]!.tasks).toHaveLength(2);
    expect(parsed.runs[0]!.tasks[1]!.sessionKey).toBeNull();
    expect(parsed.runs[0]!.tasks[1]!.after).toEqual(["t-1"]);
  });

  it("parses check results and indexes every linked collaboration, including old snapshots", () => {
    const checks = [
      { item: "git:clean", ok: true, detail: "" },
      { item: "git:pushed", ok: false, detail: "当前分支没有上游分支" },
      { item: "file:report", ok: null, detail: "设备离线，未检查" },
    ];
    const board = parseBoard({ at: 1, runs: [], dispatches: [
      { ...makeDispatch(), checks: [...checks, { item: "bad" }], teamRunIds: ["a", "b"] },
      { ...makeDispatch({ id: "old", teamRunId: "legacy" }), checks: undefined },
    ] });
    expect(board.dispatches[0]).toMatchObject({ checks, teamRunId: "b" });
    expect(board.dispatches[1]?.checks).toEqual([]);
    expect([...dispatchByTeamRun(board.dispatches).keys()]).toEqual(["a", "b", "legacy"]);
  });

  it("keeps explicit run and task IDs and never substitutes a different dispatch", () => {
    const source = makeDispatch({ id: "source", status: "accepted" });
    const legacy = makeDispatch({ id: "legacy", teamRunId: "r1", teamRunIds: ["r2", "r1"] });
    const board = parseBoard({
      dispatches: [source, legacy],
      runs: [
        makeRun({ id: "r1", dispatchId: source.id, tasks: [
          makeTask({ runId: "r1", dispatchId: source.id }),
          makeTask({ runId: "other", dispatchId: source.id }),
          makeTask({ runId: "r1", dispatchId: legacy.id }),
        ] }),
        makeRun({ id: "r2", dispatchId: "outside-window" }),
      ],
    });
    expect(board.runs[0]?.tasks).toEqual([makeTask({ runId: "r1", dispatchId: source.id })]);
    const byRun = dispatchByTeamRun(board.dispatches, board.runs);
    expect(byRun.get("r1")?.id).toBe(source.id);
    expect(byRun.has("r2")).toBe(false);
    expect(teamRunForDispatch(source, board.runs)?.id).toBe("r1");
    expect(teamRunForDispatch(legacy, board.runs)).toBeUndefined();
  });

  it("drops malformed entries individually instead of failing the whole board", () => {
    const longNote = "错".repeat(BOARD_NOTE_MAX + 50);
    const parsed = parseBoard({
      at: 3_000_000,
      dispatches: [
        makeDispatch({ id: "ok-1", botName: "   " }),
        { ...makeDispatch({ id: "bad-key" }), sessionKey: "invalid-key" },
        { ...makeDispatch({ id: "bad-status" }), status: "unknown" },
        { ...makeDispatch({ id: "bad-rework" }), reworkCount: -1 },
        { ...makeDispatch({ id: "bad-done" }), doneWhen: "not-array" },
        { ...makeDispatch({ id: "bad-ts" }), updatedAt: "nope" },
        null,
      ],
      runs: [
        {
          ...makeRun({ id: "run-ok" }),
          tasks: [
            makeTask({ id: "t-ok", note: longNote }),
            { ...makeTask({ id: "t-bad-status" }), status: "mystery" },
            { ...makeTask({ id: "t-bad-key" }), sessionKey: "not-a-key" },
            { ...makeTask({ id: "t-bad-after" }), after: "t-ok" },
            { ...makeTask({ id: "t-bad-rounds" }), rounds: -2 },
          ],
        },
        { ...makeRun({ id: "run-bad-lead" }), leadKey: "bad" },
        { ...makeRun({ id: "run-bad-status" }), status: "crashed" },
        { ...makeRun({ id: "run-bad-tasks" }), tasks: null },
      ],
    });

    expect(parsed.dispatches).toHaveLength(1);
    expect(parsed.dispatches[0]!.id).toBe("ok-1");
    expect(parsed.dispatches[0]!.botName).toBe("bot-main");
    expect(parsed.runs).toHaveLength(1);
    expect(parsed.runs[0]!.id).toBe("run-ok");
    expect(parsed.runs[0]!.tasks).toHaveLength(1);
    expect(parsed.runs[0]!.tasks[0]!.id).toBe("t-ok");
    expect(parsed.runs[0]!.tasks[0]!.note).toHaveLength(BOARD_NOTE_MAX);
  });

  it("handles non-object payloads and enforces list caps after dropping bad rows", () => {
    expect(parseBoard(null)).toEqual({ dispatches: [], runs: [], at: 0 });
    expect(parseBoard("invalid")).toEqual({ dispatches: [], runs: [], at: 0 });

    const manyDispatches = [
      { id: "bad" },
      ...Array.from({ length: BOARD_MAX_DISPATCHES + 5 }, (_, i) => makeDispatch({ id: `d-${i}` })),
    ];
    const manyRuns = [
      { id: "bad" },
      ...Array.from({ length: BOARD_MAX_RUNS + 5 }, (_, i) => makeRun({ id: `r-${i}` })),
    ];
    const parsed = parseBoard({ dispatches: manyDispatches, runs: manyRuns, at: -1 });
    expect(parsed.dispatches).toHaveLength(BOARD_MAX_DISPATCHES);
    expect(parsed.dispatches[0]!.id).toBe("d-0");
    expect(parsed.runs).toHaveLength(BOARD_MAX_RUNS);
    expect(parsed.runs[0]!.id).toBe("r-0");
    expect(parsed.at).toBe(0);
  });

  it("parses waiting items strictly, drops malformed entries, and enforces BOARD_MAX_WAITING", () => {
    const manyWaiting = [
      null,
      { id: "bad-key", sessionKey: "oops", kind: "request", text: "x", since: 1 },
      { id: "bad-kind", sessionKey: KEY_A, kind: "unknown", text: "x", since: 1 },
      { id: "empty-text", sessionKey: KEY_A, kind: "error", text: "   ", since: 1 },
      makeWaiting({
        id: "request:q1",
        requestId: "q1",
        requestKind: "question",
        question: "选择部署环境？",
        options: ["灰度", "生产"],
        singleChoice: true,
        text: "选择部署环境？",
      }),
      makeWaiting({
        id: "request:q-bad-single",
        requestId: "q-bad-single",
        requestKind: "permission",
        singleChoice: true,
      }),
      ...Array.from({ length: BOARD_MAX_WAITING + 5 }, (_, i) => makeWaiting({ id: `request:extra-${i}`, requestId: `extra-${i}` })),
    ];

    const parsed = parseBoard({ at: 4_000, dispatches: [], runs: [], waiting: manyWaiting });
    expect(parsed.waiting).toHaveLength(BOARD_MAX_WAITING);
    expect(parsed.waiting![0]).toMatchObject({
      id: "request:q1",
      requestKind: "question",
      question: "选择部署环境？",
      options: ["灰度", "生产"],
      singleChoice: true,
    });
    expect(parsed.waiting![1]?.singleChoice).toBeUndefined();
    expect(waitingKindLabel(parsed.waiting![0]!)).toBe("提问");
    expect(waitingKindLabel(parsed.waiting![1]!)).toBe("待审批");
    expect(waitingKindLabel({ kind: "decide" })).toBe("待你决定");
    expect(waitingKindLabel({ kind: "error" })).toBe("出错");
  });
});

describe("waiting snooze helpers", () => {
  function memoryStorage(): Storage {
    const map = new Map<string, string>();
    return {
      get length() { return map.size; },
      clear: () => map.clear(),
      getItem: (k: string) => map.get(k) ?? null,
      key: (i: number) => [...map.keys()][i] ?? null,
      removeItem: (k: string) => { map.delete(k); },
      setItem: (k: string, v: string) => { map.set(k, v); },
    };
  }

  it("hides snoozed items for 1 hour, reappears on expiry or content change, and isolates by account scope", () => {
    const storage = memoryStorage();
    const now = 5_000_000;
    const item = makeWaiting();
    const keyA = waitingSnoozeStorageKey("core-a");
    const keyB = waitingSnoozeStorageKey("core-b");
    expect(keyA).toBe(`${BOARD_WAITING_SNOOZE_KEY}:core-a`);
    expect(waitingSnoozeStorageKey()).toBe(BOARD_WAITING_SNOOZE_KEY);

    const snoozed = snoozeWaitingItem({}, item, now);
    storage.setItem(keyA, JSON.stringify({ old: { until: now + 1000, sig: "old plaintext" } }));
    expect(readWaitingSnoozes(keyA, now, storage)).toEqual({});
    expect(storage.getItem(keyA)).toBeNull();
    writeWaitingSnoozes(keyA, snoozed, now, storage);
    expect(snoozed[item.id]?.sig).toMatch(/^[a-f0-9]{64}$/);
    expect(storage.getItem(keyA)).not.toContain(item.text);

    expect(isWaitingSnoozed(item, readWaitingSnoozes(keyA, now + 1_000, storage), now + 1_000)).toBe(true);
    expect(visibleWaitingItems([item], readWaitingSnoozes(keyA, now + BOARD_SNOOZE_MS - 1, storage), now + BOARD_SNOOZE_MS - 1)).toEqual([]);

    // Isolated per account
    expect(visibleWaitingItems([item], readWaitingSnoozes(keyB, now + 1_000, storage), now + 1_000)).toEqual([item]);

    // Reappears immediately when request id or content changes
    const newReq = makeWaiting({ id: "request:req-2", requestId: "req-2" });
    const changedText = makeWaiting({ text: "Bash：git push --force" });
    const changedSince = makeWaiting({ since: item.since + 5_000 });
    expect(visibleWaitingItems([newReq, changedText, changedSince], snoozed, now + 1_000)).toEqual([newReq, changedText, changedSince]);

    // Reappears after 1 hour and prunes expired storage key
    expect(visibleWaitingItems([item], readWaitingSnoozes(keyA, now + BOARD_SNOOZE_MS, storage), now + BOARD_SNOOZE_MS)).toEqual([item]);
    expect(storage.getItem(keyA)).toBeNull();
  });
});

describe("board pure helpers", () => {
  it("splits active and ended dispatches/runs and counts active items", () => {
    const board: CliBoard = {
      at: 5_000,
      dispatches: [
        makeDispatch({ id: "d-user", status: "needs_user" }),
        makeDispatch({ id: "d-rev", status: "reviewing" }),
        makeDispatch({ id: "d-run", status: "running" }),
        makeDispatch({ id: "d-acc", status: "accepted" }),
        makeDispatch({ id: "d-can", status: "cancelled" }),
      ],
      runs: [
        makeRun({ id: "r-act", status: "active" }),
        makeRun({ id: "r-pau", status: "paused" }),
        makeRun({ id: "r-fin", status: "finished" }),
        makeRun({ id: "r-can", status: "cancelled" }),
      ],
    };

    const split = splitBoard(board);
    expect(split.active.dispatches.map((d) => d.id)).toEqual(["d-user", "d-rev", "d-run"]);
    expect(split.ended.dispatches.map((d) => d.id)).toEqual(["d-acc", "d-can"]);
    expect(split.active.runs.map((r) => r.id)).toEqual(["r-act", "r-pau"]);
    expect(split.ended.runs.map((r) => r.id)).toEqual(["r-fin", "r-can"]);
    expect(split.activeCount).toBe(5);
  });

  it("resolves task dependency titles and formats waiting copy", () => {
    const tasks: CliBoardTask[] = [
      makeTask({ id: "t1", title: "定义接口" }),
      makeTask({ id: "t2", title: "补齐单测" }),
      makeTask({ id: "t3", title: "联调验收", status: "waiting", after: ["t1", "t2", "t1", "t-missing"] }),
      makeTask({ id: "t4", title: "已就绪", status: "ready", after: ["t1"] }),
    ];

    expect(resolveTaskDependencies(tasks[2]!, tasks)).toEqual(["定义接口", "补齐单测", "t-missing"]);
    expect(formatWaitingDependencies(tasks[2]!, tasks)).toBe("等 定义接口、补齐单测、t-missing");
    expect(formatWaitingDependencies(tasks[3]!, tasks)).toBeNull();
    expect(formatWaitingDependencies(makeTask({ status: "waiting", after: [] }), tasks)).toBeNull();
  });

  it("links dispatches and collaboration runs via teamRunId", () => {
    const oldEnded = makeDispatch({ id: "d-old", status: "accepted", teamRunId: "run-1", updatedAt: 9_000 });
    const live = makeDispatch({ id: "d-live", status: "reviewing", teamRunId: "run-1", updatedAt: 5_000 });
    const standalone = makeDispatch({ id: "d-solo" });
    const run = makeRun({ id: "run-1" });

    const byRun = dispatchByTeamRun([oldEnded, live, standalone]);
    expect(byRun.get("run-1")?.id).toBe("d-live");
    expect(byRun.size).toBe(1);
    expect(teamRunForDispatch(live, [run])?.id).toBe("run-1");
    expect(teamRunForDispatch(standalone, [run])).toBeUndefined();
  });

  it("formats relative timestamps concisely", () => {
    const now = 10 * 24 * 60 * 60 * 1000;
    expect(formatRelativeTime(0, now)).toBe("");
    expect(formatRelativeTime(now + 5_000, now)).toBe("刚刚");
    expect(formatRelativeTime(now - 30_000, now)).toBe("刚刚");
    expect(formatRelativeTime(now - 5 * 60_000, now)).toBe("5 分钟前");
    expect(formatRelativeTime(now - 3 * 3_600_000, now)).toBe("3 小时前");
    expect(formatRelativeTime(now - 2 * 24 * 3_600_000, now)).toBe("2 天前");
  });
});

describe("fetchBoard", () => {
  it("calls GET /api/cli-agents/board with signal and parses response strictly", async () => {
    const fetchMock = vi.fn(async (_url: string, _init?: RequestInit) =>
      new Response(JSON.stringify({
        at: 12_345,
        dispatches: [makeDispatch({ id: "d-good" }), { id: "d-bad", sessionKey: "oops" }],
        runs: [makeRun({ id: "r-good", leadKey: KEY_C })],
      }), { status: 200 }),
    );
    vi.stubGlobal("fetch", fetchMock);
    const controller = new AbortController();

    const board = await fetchBoard(controller.signal);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock.mock.calls[0]![0]).toBe("/api/cli-agents/board");
    const init = fetchMock.mock.calls[0]![1]!;
    expect(init.method ?? "GET").toBe("GET");
    expect(init.body).toBeUndefined();
    expect(init.signal?.aborted).toBe(false);
    expect(board.at).toBe(12_345);
    expect(board.dispatches.map((d) => d.id)).toEqual(["d-good"]);
    expect(board.runs.map((r) => r.id)).toEqual(["r-good"]);
  });

  it("forwards cancellation of an in-flight activity request to fetch", async () => {
    const fetchMock = vi.fn((_url: string, _init?: RequestInit) => new Promise<Response>(() => {}));
    vi.stubGlobal("fetch", fetchMock);
    const controller = new AbortController();
    const pending = fetchBoard(controller.signal);
    const requestSignal = fetchMock.mock.calls[0]![1]!.signal!;
    expect(requestSignal.aborted).toBe(false);
    controller.abort();
    expect(requestSignal.aborted).toBe(true);
    await expect(pending).rejects.toBe(controller.signal.reason);
  });
});

describe("Agent activity", () => {
  it("distinguishes a settled run from successful tasks, including failed starts without a session", () => {
    const ok = makeTask({ status: "succeeded" });
    const tasks = [ok, makeTask({ id: "t2", status: "failed", sessionKey: null })];
    expect(runActivity({ status: "finished", tasks })).toEqual({
      label: "已结束", resultLine: "1 成功 · 1 失败", hasObstacles: true, allSucceeded: false, succeeded: 1,
    });
    expect(runActivity({ status: "finished", tasks: [ok] }).label).toBe("已完成");
    expect(runActivity({ status: "cancelled", tasks: [ok] }).label).toBe("已取消");
    expect(runActivity({ status: "finished", tasks: [] })).toEqual({
      label: "已结束", resultLine: null, hasObstacles: false, allSucceeded: false, succeeded: 0,
    });
  });

  it("keeps live progress separate from blocked or cancelled work", () => {
    const tasks = BOARD_TASK_STATUSES.map(status => makeTask({ id: status, status }));
    expect(runActivity({ status: "paused", tasks })).toEqual({
      label: "已暂停", resultLine: "1/7 成功 · 1 失败 · 1 阻塞 · 1 取消 · 1 进行中 · 2 等待中", hasObstacles: true, allSucceeded: false, succeeded: 1,
    });
    expect(runActivity({ status: "finished", tasks }).resultLine).toContain("3 未完成");
  });

  it("counts an explicitly linked live run once without merging reused sessions or legacy hints", () => {
    const dispatch = makeDispatch({ teamRunId: "legacy" });
    const runs = [
      makeRun({ id: "owned", dispatchId: dispatch.id }),
      makeRun({ id: "legacy" }),
      makeRun({ id: "reused", dispatchId: "previous" }),
      makeRun({ id: "other", dispatchId: dispatch.id, leadKey: KEY_B }),
      makeRun({ id: "past", status: "finished" }),
    ];
    const byKey = new Map([[KEY_A, {
      key: KEY_A, phase: "dispatched" as const, rank: 31, counted: false, since: 100,
      dispatch: { ...dispatch, status: "running" as const },
    }]]);
    expect(openActivityCount({ byKey }, runs)).toBe(4);
    expect(openActivityCount(null, runs)).toBe(4);
    expect(splitBoard({ dispatches: [dispatch], runs }).activeCount).toBe(4);
  });
});
