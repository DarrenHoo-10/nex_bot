import { describe, expect, it } from "vitest";
import type { CliBriefKind, CliEngine, CliSessionKey, CliSessionState, CliTitleSource } from "../../../shared/cli-agents";
import layoutCases from "../../../shared/session-layout-cases.json";
import type { CliAttentionView } from "./attention";
import { device, session } from "./fixtures";
import { projectOf } from "./session-model";
import {
  buildHoverCardModel,
  buildProjectOverviewLayout,
  cleanSessionTitle,
  COLD_PROJECT_MAX_AGE_MS,
  fallbackRepoProjectName,
  isColdProjectGroup,
  orderProjectGroupBranches,
  PROJECT_GROUP_DEFAULT_LIMIT,
  resolveActiveTeamWorkerBrief,
  resolveLayoutDBrief,
  resolveMainRowPlace,
  resolveMainRowProgress,
  resolveMainRowTitle,
  resolveVisibleOverview,
  safeSidebarSummary,
  shortenTitleUrls,
  usesLegacyRepoProjectFallback,
} from "./session-overview";

const makeAttention = (
  key: ReturnType<typeof session>["key"],
  phase: CliAttentionView["phase"],
  extra: Partial<CliAttentionView> = {},
): CliAttentionView => ({
  key,
  phase,
  rank: 0,
  counted: phase === "error" || phase === "needs_you" || phase === "decide",
  since: 100,
  ...extra,
});

describe("cleanSessionTitle", () => {
  it("strips deterministic Chinese and English polite lead-in prefixes", () => {
    expect(cleanSessionTitle("我想让你看下现在移动端为什么不能滚动")).toBe("现在移动端为什么不能滚动");
    expect(cleanSessionTitle("我先让你看下项目有关协作模式的地方")).toBe("项目有关协作模式的地方");
    expect(cleanSessionTitle("帮我修复登录接口限流问题")).toBe("修复登录接口限流问题");
    expect(cleanSessionTitle("麻烦你帮我看一下支付回调为什么重复")).toBe("支付回调为什么重复");
    expect(cleanSessionTitle("你去看下 Codex 为什么没有标题")).toBe("Codex 为什么没有标题");
    expect(cleanSessionTitle("你好，麻烦帮我看一下侧边栏布局")).toBe("侧边栏布局");
    expect(cleanSessionTitle("Please fix the sidebar layout")).toBe("fix the sidebar layout");
    expect(cleanSessionTitle("Can you help me debug the OAuth callback")).toBe("debug the OAuth callback");
  });

  it("preserves the original text when stripping would leave it too short", () => {
    expect(cleanSessionTitle("你好")).toBe("你好");
    expect(cleanSessionTitle("帮我看下")).toBe("帮我看下");
    expect(cleanSessionTitle("帮我改一下")).toBe("帮我改一下");
    expect(cleanSessionTitle("Help me")).toBe("Help me");
  });

  it("leaves already concise titles untouched and unwraps memory context", () => {
    expect(cleanSessionTitle("梳理渠道 ROI 并输出方案")).toBe("梳理渠道 ROI 并输出方案");
    expect(cleanSessionTitle("<nexbot-memory-context>偏好深色</nexbot-memory-context>\n帮我重构侧边栏主会话行")).toBe("重构侧边栏主会话行");
    expect(cleanSessionTitle("[NexAgent] The lead assigned you a task. Run `nex task` and follow it.")).toBe("");
  });
});

describe("resolveMainRowTitle", () => {
  it("follows priority: user rename > collaboration title > native/memory title > cleaned prompt > engine fallback (never cwd)", () => {
    const s = session({ engine: "agy", title: "帮我看下登录页为什么卡顿", cwd: "/Users/dev" });
    expect(resolveMainRowTitle({ session: s, rename: "帮我看下登录页", teamTitle: "登录优化协作" })).toBe("帮我看下登录页");
    expect(resolveMainRowTitle({ session: s, teamTitle: "登录优化协作" })).toBe("登录优化协作");
    expect(resolveMainRowTitle({ session: s })).toBe("登录页为什么卡顿");
    expect(resolveMainRowTitle({ session: { engine: "claude", title: "帮我梳理服务端架构", titleSource: "native" } })).toBe("帮我梳理服务端架构");
    expect(resolveMainRowTitle({ session: { engine: "codex", title: "Web 侧边栏会话概览优化", titleSource: "memory" } })).toBe("Web 侧边栏会话概览优化");
    expect(resolveMainRowTitle({ session: { engine: "agy", title: "" } })).toBe("Antigravity 会话");
  });
});

describe("shortenTitleUrls", () => {
  it("shortens GitHub URLs to owner/repo and other URLs to hostname for display only", () => {
    expect(shortenTitleUrls("看下这个项目 https://github.com/acme/sample-cli 能不能切"))
      .toBe("看下这个项目 acme/sample-cli 能不能切");
    expect(shortenTitleUrls("认真调研下https://github.com/acme/mail-kit 这个仓库"))
      .toBe("认真调研下 acme/mail-kit 这个仓库");
    expect(shortenTitleUrls("为什么不能拉取https://github.com/demo-org/sample_app这个项目"))
      .toBe("为什么不能拉取 demo-org/sample_app 这个项目");
    expect(shortenTitleUrls("克隆 https://github.com/org/repo.git/tree/main?tab=1#readme"))
      .toBe("克隆 org/repo");
    expect(shortenTitleUrls("查看 https://github.com/explore 和 https://github.com/settings/tokens"))
      .toBe("查看 github.com 和 github.com");
    expect(shortenTitleUrls("参考 https://docs.example.com/en/docs/cli/overview 与 https://www.example.com/a/b."))
      .toBe("参考 docs.example.com 与 example.com.");
    expect(shortenTitleUrls("普通标题没有链接")).toBe("普通标题没有链接");
  });
});

describe("resolveMainRowProgress", () => {
  const s = session({ nativeId: "main", title: "登录接口限流方案" });

  it("prioritizes waiting with concrete approval or question details", () => {
    expect(resolveMainRowProgress({
      title: s.title,
      tone: "waiting",
      waiting: true,
      asked: 1,
      waitingLine: "要运行 git push origin dev",
      hasChildWaiting: false,
      lastSummary: "旧摘要",
    })).toMatchObject({
      tone: "waiting",
      statusLabel: "等你批准",
      separator: "colon",
      text: "git push origin dev",
      emphasis: "waiting",
    });

    expect(resolveMainRowProgress({
      title: s.title,
      tone: "waiting",
      waiting: true,
      asked: 1,
      waitingLine: "用方案 A 还是 B？",
      hasChildWaiting: false,
    })).toMatchObject({
      tone: "waiting",
      statusLabel: "问你",
      separator: "colon",
      text: "用方案 A 还是 B？",
    });

    // Preserves direct waitingFor / waitingLine wording like "等待批准命令执行" without stuttering.
    const wf = resolveMainRowProgress({
      title: s.title,
      tone: "waiting",
      waiting: true,
      asked: 1,
      waitingFor: "等待批准命令执行",
      hasChildWaiting: false,
    });
    expect(wf).toMatchObject({
      tone: "waiting",
      statusLabel: "等待批准命令执行",
      emphasis: "waiting",
    });
    expect(wf.text).toBeUndefined();
    const wl = resolveMainRowProgress({
      title: s.title,
      tone: "waiting",
      waiting: true,
      asked: 1,
      waitingLine: "等待批准命令执行",
      hasChildWaiting: false,
    });
    expect(wl).toMatchObject({
      tone: "waiting",
      statusLabel: "等待批准命令执行",
      emphasis: "waiting",
    });
    expect(wl.text).toBeUndefined();
  });

  it("formats errors ahead of team and running states", () => {
    expect(resolveMainRowProgress({
      title: s.title,
      tone: "idle",
      waiting: false,
      asked: 0,
      hasChildWaiting: false,
      attention: makeAttention(s.key, "error", { error: "API Error: HTTP 504 gateway timeout" }),
      team: { status: "active", working: 2, waiting: 0, done: 1, total: 3 },
    })).toMatchObject({
      tone: "failed",
      statusLabel: "出错",
      separator: "colon",
      text: "模型服务响应超时",
      emphasis: "error",
    });
  });

  it("shows collaboration worker progress with completion ratio", () => {
    expect(resolveMainRowProgress({
      title: s.title,
      tone: "running",
      waiting: false,
      asked: 0,
      hasChildWaiting: false,
      team: { status: "active", working: 3, waiting: 0, done: 2, total: 5 },
    })).toMatchObject({
      tone: "running",
      statusLabel: "3 个 Agent 工作中",
      separator: "dot",
      text: "已完成 2/5",
    });
  });

  it("shows running activity, then latest turn summary, deduplicating title repeats", () => {
    expect(resolveMainRowProgress({
      title: s.title,
      tone: "running",
      waiting: false,
      asked: 0,
      hasChildWaiting: false,
      attention: makeAttention(s.key, "working", { mobilePreview: "正在检查 OAuth 回调" }),
    })).toMatchObject({
      tone: "running",
      statusLabel: "运行中",
      separator: "dot",
      text: "正在检查 OAuth 回调",
    });

    expect(resolveMainRowProgress({
      title: s.title,
      tone: "idle",
      waiting: false,
      asked: 0,
      hasChildWaiting: false,
      lastSummary: "已完成 Redis 滑动窗口限流修复。补充了单测。",
    })).toEqual({
      text: "已完成 Redis 滑动窗口限流修复。",
    });

    // Deduplicates when lastSummary equals the title.
    expect(resolveMainRowProgress({
      title: "登录接口限流方案",
      tone: "idle",
      waiting: false,
      asked: 0,
      hasChildWaiting: false,
      lastSummary: "登录接口限流方案",
    })).toEqual({});
  });

  it("filters unsafe secrets out of sidebar summaries", () => {
    expect(safeSidebarSummary("Authorization: Bearer sk-1234567890abcdef1234567890")).toBeUndefined();
    expect(safeSidebarSummary("```bash\nrm -rf /\n```")).toBeUndefined();
  });
});

describe("resolveMainRowPlace", () => {
  const mac = device({ id: "mac", name: "办公 Mac Mini", online: true });
  const win = device({ id: "win", name: "Windows 台式机", online: false });
  const proj = projectOf(session({ cwd: "/work/demo_app" }));

  it("shows device name only in all-devices mode when more than one device exists", () => {
    expect(resolveMainRowPlace({ project: proj, online: true, device: mac, deviceCount: 2, activeDeviceId: null })).toEqual({
      project: "demo_app",
      device: "办公 Mac Mini",
      full: "demo_app · 办公 Mac Mini",
    });
    expect(resolveMainRowPlace({ project: proj, online: true, device: mac, deviceCount: 2, activeDeviceId: "mac" })).toEqual({
      project: "demo_app",
      full: "demo_app",
    });
    expect(resolveMainRowPlace({ project: proj, online: true, device: mac, deviceCount: 1, activeDeviceId: null })).toEqual({
      project: "demo_app",
      full: "demo_app",
    });
    expect(resolveMainRowPlace({ project: proj, online: false, device: win, deviceCount: 2, activeDeviceId: null })).toEqual({
      project: "demo_app",
      device: "Windows 台式机 · 离线",
      full: "demo_app · Windows 台式机 · 离线",
    });
  });
});

describe("Layout D project overview and hover overview card", () => {
  it("builds Layout D with cross-project Now section, priority-picked then time-sorted top 4, overflow sorted by time, and cold project demotion to Other", () => {
    const now = 1_700_000_000_000;
    const hour = 3_600_000;
    const day = 24 * hour;
    const sRun = session({ nativeId: "run", projectName: "DemoApp", title: "运行任务", state: "running", lastActivityAt: now - 10_000 });
    const sWait = session({ nativeId: "wait", projectName: "Alpha", title: "等待批准", state: "waiting", lastActivityAt: now - 20_000 });
    // Old open (5d ago), error (4h ago), unread (6h ago), done (56m ago), done (8h ago), done (1d ago):
    // Priority pick selects: open (5d), error (4h), unread (6h), done (56m) as the featured 4,
    // THEN sorts those 4 newest-first: done (56m) -> error (4h) -> unread (6h) -> open (5d).
    // Overflow gets done (8h) -> done (1d), also sorted newest-first!
    const sOpen = session({ nativeId: "open", projectName: "DemoApp", title: "侧边栏改版", briefKind: "open", brief: "还差：补测", lastActivityAt: now - 5 * day });
    const sErr = session({ nativeId: "err", projectName: "DemoApp", title: "报错任务", briefKind: "error", brief: "出错了 · 403", lastActivityAt: now - 4 * hour });
    const sUnread = session({ nativeId: "unread", projectName: "DemoApp", title: "未读结果", briefKind: "done", brief: "刚完成检查。", lastActivityAt: now - 6 * hour });
    const sDoneNew = session({ nativeId: "done1", projectName: "DemoApp", title: "同名任务", briefKind: "done", brief: "第一条结论", lastActivityAt: now - 56 * 60_000 });
    const sDoneMid = session({ nativeId: "done2", projectName: "DemoApp", title: "同名任务", briefKind: "done", brief: "第二条结论", lastActivityAt: now - 8 * hour });
    const sDoneOld = session({ nativeId: "done3", projectName: "DemoApp", title: "较早任务", briefKind: "done", brief: "旧结论", lastActivityAt: now - 1 * day });
    const sAlpha = session({ nativeId: "alpha", projectName: "Alpha", title: "服务检查", briefKind: "done", brief: "状态正常。", lastActivityAt: now - 2 * day });
    const sLoose = session({ nativeId: "loose", title: "随便聊聊", lastActivityAt: now - 3 * day });

    const layout = buildProjectOverviewLayout(
      [sRun, sWait, sOpen, sErr, sUnread, sDoneNew, sDoneMid, sDoneOld, sAlpha, sLoose].map((s) => ({ session: s, depth: 0, childCount: 0, guides: [] })),
      {
        isWaiting: (s) => s.state === "waiting",
        isLive: (s) => s.state === "running",
        isUnread: (s) => s.nativeId === "unread",
        isError: (s) => s.briefKind === "error",
        isOpen: (s) => s.briefKind === "open",
        titleOf: (s) => s.title,
        now,
      },
    );

    expect(PROJECT_GROUP_DEFAULT_LIMIT).toBe(4);
    expect(layout.nowBranches.map((b) => b.root.nativeId)).toEqual(["wait", "run"]);
    expect(layout.groups.map((g) => [g.name, g.openCount])).toEqual([
      ["DemoApp", 1],
      ["Alpha", 0],
    ]);
    // Featured 4 = [done1 (56m), err (4h), unread (6h), open (5d)] sorted newest-first;
    // Overflow = [done2 (8h), done3 (1d)] sorted newest-first.
    expect(layout.groups[0]!.branches.map((b) => [b.root.nativeId, b.duplicateTitle])).toEqual([
      ["done1", true],
      ["err", false],
      ["unread", false],
      ["open", false],
      ["done2", true],
      ["done3", false],
    ]);
    expect(layout.otherBranches.map((b) => b.root.nativeId)).toEqual(["loose"]);
  });

  it("priority-picks top 4 rows in orderProjectGroupBranches then sorts featured and overflow by recency", () => {
    const now = 1_700_000_000_000;
    const h = 3_600_000;
    const mk = (id: string, ageH: number, flags: { isOpen?: boolean; isError?: boolean; unread?: boolean } = {}) => {
      const s = session({ nativeId: id, projectName: "Alpha", title: id, lastActivityAt: now - ageH * h });
      return {
        root: s,
        waiting: false,
        live: false,
        unread: Boolean(flags.unread),
        isError: Boolean(flags.isError),
        isOpen: Boolean(flags.isOpen),
        duplicateTitle: false,
        entries: [{ session: s, depth: 0, childCount: 0, guides: [] }],
      };
    };
    // 6 branches: 1 very old open (120h), 1 old error (72h), 1 old unread (96h), 3 recent done (1h, 2h, 3h).
    // Priority picks: open(120h), error(72h), unread(96h), done(1h) -> sorted by time: done(1h), error(72h), unread(96h), open(120h).
    // Overflow: done(2h), done(3h) -> sorted by time: done(2h), done(3h).
    const ordered = orderProjectGroupBranches([
      mk("open-5d", 120, { isOpen: true }),
      mk("err-3d", 72, { isError: true }),
      mk("unread-4d", 96, { unread: true }),
      mk("done-3h", 3),
      mk("done-1h", 1),
      mk("done-2h", 2),
    ]);
    expect(ordered.map((b) => b.root.nativeId)).toEqual([
      "done-1h",
      "err-3d",
      "unread-4d",
      "open-5d",
      "done-2h",
      "done-3h",
    ]);
  });

  it("demotes cold project groups (>7d with no open/error/unread/waiting/live) into Other while keeping active or attention groups standalone", () => {
    const now = 1_700_000_000_000;
    const day = 24 * 3_600_000;
    expect(COLD_PROJECT_MAX_AGE_MS).toBe(7 * day);

    const sColdOld = session({ nativeId: "cold1", projectName: "ColdTool", title: "旧脚本", briefKind: "done", brief: "已完成。", lastActivityAt: now - 8 * day });
    const sColdOlder = session({ nativeId: "cold2", projectName: "ColdTool", title: "更旧脚本", briefKind: "done", brief: "已归档。", lastActivityAt: now - 12 * day });
    const sBoundary = session({ nativeId: "exact7d", projectName: "Edge7d", title: "刚好七天", briefKind: "done", brief: "边界内。", lastActivityAt: now - 7 * day });
    const sOldOpen = session({ nativeId: "old-open", projectName: "OldOpen", title: "十天前未完成", briefKind: "open", brief: "还差：验收", lastActivityAt: now - 10 * day });
    const sOldErr = session({ nativeId: "old-err", projectName: "OldErr", title: "十天前报错", briefKind: "error", brief: "出错了", lastActivityAt: now - 10 * day });
    const sOldUnread = session({ nativeId: "old-unread", projectName: "OldUnread", title: "十天前未读", briefKind: "done", brief: "结果待看", lastActivityAt: now - 10 * day });
    const sNowLive = session({ nativeId: "now-live", projectName: "HasNow", title: "正在跑", state: "running", lastActivityAt: now - 1000 });
    const sNowOldDone = session({ nativeId: "now-old", projectName: "HasNow", title: "十天前旧会话", briefKind: "done", brief: "历史记录", lastActivityAt: now - 10 * day });
    const sLoose = session({ nativeId: "loose", title: "临时会话", lastActivityAt: now - 9 * day });

    const layout = buildProjectOverviewLayout(
      [sColdOld, sColdOlder, sBoundary, sOldOpen, sOldErr, sOldUnread, sNowLive, sNowOldDone, sLoose]
        .map((s) => ({ session: s, depth: 0, childCount: 0, guides: [] })),
      {
        isWaiting: () => false,
        isLive: (s) => s.state === "running",
        isUnread: (s) => s.nativeId === "old-unread",
        isError: (s) => s.briefKind === "error",
        isOpen: (s) => s.briefKind === "open",
        titleOf: (s) => s.title,
        now,
      },
    );

    // ColdTool (>7d, no open/error/unread/now) is demoted into Other; Edge7d (exact 7d), HasNow, OldErr, OldOpen, OldUnread stay standalone (sorted by latestAt desc, name asc).
    expect(layout.groups.map((g) => g.name)).toEqual([
      "Edge7d",
      "HasNow",
      "OldErr",
      "OldOpen",
      "OldUnread",
    ]);
    // Other contains cold1 (8d), loose (9d), cold2 (12d) sorted newest-first.
    expect(layout.otherBranches.map((b) => [b.root.nativeId, b.root.projectName])).toEqual([
      ["cold1", "ColdTool"],
      ["loose", undefined],
      ["cold2", "ColdTool"],
    ]);

    expect(
      isColdProjectGroup(
        { latestAt: now - 7 * day - 1, openCount: 0, branches: layout.otherBranches.slice(0, 1) },
        { now, hasNowBranch: false },
      ),
    ).toBe(true);
    expect(
      isColdProjectGroup(
        { latestAt: now - 7 * day - 1, openCount: 0, branches: layout.otherBranches.slice(0, 1) },
        { now, hasNowBranch: true },
      ),
    ).toBe(false);
  });

  it("resolves Layout D brief semantically using briefKind without prefix guessing", () => {
    expect(
      resolveLayoutDBrief({
        session: { brief: "收信域名待确认", briefKind: "open" },
        title: "邮件功能",
      }),
    ).toEqual({ text: "收信域名待确认", kind: "open" });
    expect(
      resolveLayoutDBrief({
        session: { brief: "出错了 · 403", briefKind: "error" },
        title: "新建会话",
      }),
    ).toEqual({ text: "出错了 · 403", kind: "error" });
    expect(
      resolveLayoutDBrief({
        session: { brief: "已完成重构。", briefKind: "done" },
        title: "重构",
      }),
    ).toEqual({ text: "已完成重构。", kind: "done" });
  });

  it("builds hover card with title, doing, remaining, and top 5 subtasks + overflow count", () => {
    const workers = Array.from({ length: 7 }, (_, i) => ({
      id: `w-${i}`,
      runId: "r1",
      name: `agy-${i}`,
      engine: "agy" as const,
      sessionKey: `dev:agy:w${i}` as ReturnType<typeof session>["key"],
      cwd: "/work/demo_app",
      role: "实现",
      title: `子任务 ${i + 1}`,
      permissions: "full" as const,
      status: i === 6 ? ("waiting" as const) : i === 5 ? ("running" as const) : ("reported" as const),
      createdAt: 1000 + i,
      updatedAt: 2000 + i,
    }));
    const card = buildHoverCardModel({
      session: {
        engine: "claude",
        brief: "还差：标题来源与布局验收待确认",
        lastSummary: "已完成初版。",
        state: "running",
      },
      title: "Alpha 侧边栏、路由切换与协议重构",
      place: { project: "demo_app", full: "demo_app" },
      timeText: "2 分钟前",
      progress: {
        tone: "running",
        statusLabel: "1 个 Agent 工作中",
        separator: "dot",
        text: "已完成 5/7",
      },
      teamWorkers: workers,
    });
    expect(card.doing).toBe("1 个 Agent 工作中 · 已完成 5/7");
    expect(card.remaining).toBe("标题来源与布局验收待确认");
    expect(card.subtasks).toHaveLength(5);
    expect(card.subtasks[0]).toMatchObject({ title: "子任务 7", tone: "waiting" });
    expect(card.subtasks[1]).toMatchObject({ title: "子任务 6", tone: "running" });
    expect(card.moreSubtasks).toBe(2);
  });

  describe("resolveActiveTeamWorkerBrief and Layout D Now + hover card consistency", () => {
    const makeWorker = (
      id: string,
      title: string,
      overrides: Partial<import("./team").CliTeamWorkerView> = {},
    ): import("./team").CliTeamWorkerView => ({
      id,
      runId: "run-1",
      name: `agent-${id}`,
      engine: "agy",
      sessionKey: `dev:agy:${id}` as ReturnType<typeof session>["key"],
      cwd: "/work/proj",
      role: "实现",
      title,
      permissions: "full",
      status: "running",
      createdAt: 1000,
      updatedAt: 1000,
      ...overrides,
    });

    it("1. joins multiple working workers newest-started first, skipping non-working/unsafe titles and capping length", () => {
      const workers = [
        makeWorker("w1", "停止任务后立即释放、失败时支持重试", { createdAt: 1000, status: "running" }),
        makeWorker("w2", "帮我切换工作区时只关对应任务会话", { createdAt: 3000, status: "starting" }),
        makeWorker("w3", "已完成的历史任务", { createdAt: 4000, status: "reported" }),
        makeWorker("w4", "已停止的任务", { createdAt: 5000, status: "stopped" }),
        makeWorker("w5", "失败的任务", { createdAt: 6000, status: "failed" }),
        makeWorker("w6", "清理密钥缓存", { createdAt: 7000, status: "running" }),
        makeWorker("w7", "补齐单测", { createdAt: 2000, status: "running" }),
      ];

      const brief = resolveActiveTeamWorkerBrief(workers);
      expect(brief).toEqual({
        text: "切换工作区时只关对应任务会话 · 补齐单测 · 停止任务后立即释放、失败时支持重试",
        items: [
          { text: "切换工作区时只关对应任务会话", waiting: false },
          { text: "补齐单测", waiting: false },
          { text: "停止任务后立即释放、失败时支持重试", waiting: false },
        ],
      });

      const longBrief = resolveActiveTeamWorkerBrief([
        makeWorker("a", "甲".repeat(70), { createdAt: 2000 }),
        makeWorker("b", "乙".repeat(70), { createdAt: 1000 }),
      ]);
      expect(longBrief).toBeDefined();
      expect(Array.from(longBrief!.text).length).toBeLessThanOrEqual(120);
      expect(longBrief!.text.endsWith("…")).toBe(true);
    });

    it("2. places review workers last and omits `审查 · <task>` when that task is already listed", () => {
      const workers = [
        makeWorker("impl1", "转发服务随主进程一起退出", { createdAt: 1000, role: "实现", status: "running" }),
        makeWorker("rev1", "审查 · 转发服务随主进程一起退出", { createdAt: 4000, role: "审查", status: "running" }),
        makeWorker("impl2", "列表布局细节微调", { createdAt: 2000, role: "实现", status: "running" }),
        makeWorker("rev2", "审查 · 已收尾的旧任务", { createdAt: 5000, role: "审查", status: "running" }),
        makeWorker("rev3", "安全边界复核", { createdAt: 3000, role: "评审", status: "running" }),
        makeWorker("rev4", "回归结果核验", { createdAt: 4500, role: "验收", status: "running" }),
        makeWorker("rev5", "边界条件抽查", { createdAt: 3500, role: "复核", status: "running" }),
      ];

      const brief = resolveActiveTeamWorkerBrief(workers);
      expect(brief).toEqual({
        text: "列表布局细节微调 · 转发服务随主进程一起退出 · 审查 · 已收尾的旧任务 · 回归结果核验 · 边界条件抽查 · 安全边界复核",
        items: [
          { text: "列表布局细节微调", waiting: false },
          { text: "转发服务随主进程一起退出", waiting: false },
          { text: "审查 · 已收尾的旧任务", waiting: false },
          { text: "回归结果核验", waiting: false },
          { text: "边界条件抽查", waiting: false },
          { text: "安全边界复核", waiting: false },
        ],
      });

      const dBrief = resolveLayoutDBrief({
        session: { brief: "上一轮答复里的旧结论。", briefKind: "done" },
        title: "协作主会话",
        teamWorkers: workers,
      });
      expect(dBrief).toEqual({
        text: brief!.text,
        kind: "done",
        items: brief!.items,
      });

      // Suppresses stale brief from hover card remaining for both briefKind="done" and briefKind="open".
      for (const briefKind of ["done", "open"] as const) {
        const hoverCard = buildHoverCardModel({
          session: { engine: "claude", brief: "还差：上一轮答复里的旧结论。", briefKind, state: "running" },
          title: "协作主会话",
          progress: { tone: "running", statusLabel: "5 个 Agent 工作中", separator: "dot", text: "已完成 10/15" },
          teamWorkers: workers,
          useActiveWorkerBrief: true,
        });
        expect(hoverCard.doingBrief).toBe(dBrief!.text);
        expect(hoverCard.doingBriefItems).toEqual(dBrief!.items);
        expect(hoverCard.remaining).toBeUndefined();
      }
    });

    it("3. puts waiting workers first with waiting=true and deduplicates waiting review against existing task", () => {
      const waitingKey = "dev:agy:w-pend" as ReturnType<typeof session>["key"];
      const workers = [
        makeWorker("w-run", "常规运行任务", { createdAt: 3000, status: "running" }),
        makeWorker("w-wait", "需要用户确认变更范围", { createdAt: 1000, status: "waiting" }),
        makeWorker("w-pend", "待批准执行命令", { createdAt: 2000, status: "running", sessionKey: waitingKey }),
      ];

      const brief = resolveActiveTeamWorkerBrief(workers, {
        pending: new Map([[waitingKey, 1]]),
      });
      expect(brief).toEqual({
        text: "待批准执行命令 · 需要用户确认变更范围 · 常规运行任务",
        items: [
          { text: "待批准执行命令", waiting: true },
          { text: "需要用户确认变更范围", waiting: true },
          { text: "常规运行任务", waiting: false },
        ],
      });

      // Waiting review worker targeting an active task is still deduplicated and promotes that task to waiting-first.
      const waitingReviewDedup = resolveActiveTeamWorkerBrief([
        makeWorker("impl-a", "转发服务随主进程一起退出", { createdAt: 1000, role: "实现", status: "running" }),
        makeWorker("rev-a", "审查 · 转发服务随主进程一起退出", { createdAt: 2000, role: "审查", status: "waiting" }),
        makeWorker("impl-b", "列表布局细节微调", { createdAt: 3000, role: "实现", status: "running" }),
      ]);
      expect(waitingReviewDedup).toEqual({
        text: "转发服务随主进程一起退出 · 列表布局细节微调",
        items: [
          { text: "转发服务随主进程一起退出", waiting: true },
          { text: "列表布局细节微调", waiting: false },
        ],
      });
    });

    it("4. falls back to existing brief order when there are no active working workers", () => {
      const finishedWorkers = [
        makeWorker("done1", "已完成任务一", { status: "reported" }),
        makeWorker("stop1", "已停止任务二", { status: "stopped" }),
      ];
      expect(resolveActiveTeamWorkerBrief([])).toBeUndefined();
      expect(resolveActiveTeamWorkerBrief(finishedWorkers)).toBeUndefined();

      expect(
        resolveLayoutDBrief({
          session: { brief: "还差：真机核对", briefKind: "open", lastSummary: "旧总结" },
          title: "协作主会话",
          teamWorkers: finishedWorkers,
        }),
      ).toEqual({ text: "还差：真机核对", kind: "open" });

      const hoverCard = buildHoverCardModel({
        session: { engine: "claude", brief: "上一轮答复总结。", briefKind: "done", state: "running" },
        title: "协作主会话",
        progress: { tone: "running", statusLabel: "运行中" },
        teamWorkers: finishedWorkers,
        useActiveWorkerBrief: true,
      });
      expect(hoverCard.doingBrief).toBeUndefined();
      expect(hoverCard.doingBriefItems).toBeUndefined();
      expect(hoverCard.remaining).toBe("上一轮答复总结。");
    });
  });

  describe("shared/session-layout-cases.json cross-platform contract", () => {
    it("covers every shared fixture case for titles, summaries, cold groups, layout, briefs, team briefs, and hover cards", () => {
      const totalCases =
        layoutCases.titles.length +
        layoutCases.safeSummary.length +
        layoutCases.isColdGroup.length +
        layoutCases.layout.length +
        layoutCases.layoutDBrief.length +
        layoutCases.activeTeamWorkerBrief.length +
        layoutCases.hoverCard.length +
        layoutCases.visibleOverview.length;
      expect(totalCases).toBeGreaterThan(0);
      expect(layoutCases.titles.length).toBeGreaterThan(0);
      expect(layoutCases.safeSummary.length).toBeGreaterThan(0);
      expect(layoutCases.isColdGroup.length).toBeGreaterThan(0);
      expect(layoutCases.layout.length).toBeGreaterThan(0);
      expect(layoutCases.layoutDBrief.length).toBeGreaterThan(0);
      expect(layoutCases.activeTeamWorkerBrief.length).toBeGreaterThan(0);
      expect(layoutCases.hoverCard.length).toBeGreaterThan(0);
      expect(layoutCases.visibleOverview.length).toBeGreaterThan(0);

      for (const tc of layoutCases.titles) {
        expect(cleanSessionTitle(tc.session.title), `titles.clean:${tc.name}`).toBe(tc.expectedCleaned);
        const s = session({
          engine: tc.session.engine as CliEngine,
          title: tc.session.title,
          ...("titleSource" in tc.session && tc.session.titleSource
            ? { titleSource: tc.session.titleSource as CliTitleSource }
            : {}),
        });
        expect(
          resolveMainRowTitle({
            session: s,
            rename: "rename" in tc ? tc.rename : undefined,
            teamTitle: "teamTitle" in tc ? tc.teamTitle : undefined,
          }),
          `titles.resolve:${tc.name}`,
        ).toBe(tc.expectedTitle);
      }

      for (const tc of layoutCases.safeSummary) {
        const actual = safeSidebarSummary(tc.raw) ?? null;
        expect(actual, `safeSummary:${tc.name}`).toBe(tc.expected);
        if (actual !== null) {
          expect(actual.length, `safeSummary.utf16:${tc.name}`).toBeLessThanOrEqual(120);
        }
      }

      for (const tc of layoutCases.isColdGroup) {
        const branches = tc.branches.map((b, idx) => {
          const s = session({ nativeId: `cold-check-${idx}`, lastActivityAt: tc.latestAt });
          return {
            root: s,
            waiting: Boolean("waiting" in b && b.waiting),
            live: Boolean("live" in b && b.live),
            unread: Boolean("unread" in b && b.unread),
            isError: Boolean("isError" in b && b.isError),
            isOpen: Boolean("isOpen" in b && b.isOpen),
            duplicateTitle: false,
            entries: [{ session: s, depth: 0, childCount: 0, guides: [] }],
          };
        });
        expect(
          isColdProjectGroup(
            { latestAt: tc.latestAt, openCount: tc.openCount, branches },
            { now: layoutCases.now, hasNowBranch: tc.hasNowBranch },
          ),
          `isColdGroup:${tc.name}`,
        ).toBe(tc.expected);
      }

      for (const tc of layoutCases.layout) {
        const flagsByKey = new Map<string, { waiting: boolean; live: boolean; unread: boolean; isError: boolean; isOpen: boolean }>();
        const outline = tc.sessions.map((row) => {
          const key = row.key as CliSessionKey;
          flagsByKey.set(key, {
            waiting: Boolean("waiting" in row && row.waiting),
            live: Boolean("live" in row && row.live),
            unread: Boolean("unread" in row && row.unread),
            isError: Boolean("isError" in row && row.isError),
            isOpen: Boolean("isOpen" in row && row.isOpen),
          });
          const s = session({
            key,
            nativeId: row.nativeId,
            title: row.title,
            state: ("state" in row && typeof row.state === "string" ? row.state : "idle") as CliSessionState,
            lastActivityAt: row.lastActivityAt,
            ...("projectName" in row && typeof row.projectName === "string" ? { projectName: row.projectName } : {}),
            ...("repoRoot" in row && typeof row.repoRoot === "string" ? { repoRoot: row.repoRoot } : {}),
            ...("brief" in row && typeof row.brief === "string" ? { brief: row.brief } : {}),
            ...("briefKind" in row && typeof row.briefKind === "string" ? { briefKind: row.briefKind as CliBriefKind } : {}),
          });
          return {
            session: s,
            depth: "depth" in row && typeof row.depth === "number" ? row.depth : 0,
            childCount: "childCount" in row && typeof row.childCount === "number" ? row.childCount : 0,
            guides: [] as number[],
          };
        });
        const allowRepoFallback = "allowRepoFallback" in tc && typeof tc.allowRepoFallback === "boolean"
          ? tc.allowRepoFallback
          : usesLegacyRepoProjectFallback(outline.map((entry) => entry.session));
        const actual = buildProjectOverviewLayout(outline, {
          isWaiting: (_root, entries) => entries.some((e) => flagsByKey.get(e.session.key)?.waiting),
          isLive: (_root, entries) => entries.some((e) => flagsByKey.get(e.session.key)?.live),
          isUnread: (root) => Boolean(flagsByKey.get(root.key)?.unread),
          isError: (root) => Boolean(flagsByKey.get(root.key)?.isError),
          isOpen: (root) => Boolean(flagsByKey.get(root.key)?.isOpen),
          titleOf: (root) => root.title,
          allowRepoFallback,
          now: tc.now,
        });
        expect(
          actual.nowBranches.map((b) => ({ key: b.root.key, duplicateTitle: b.duplicateTitle })),
          `layout.now:${tc.name}`,
        ).toEqual(tc.expectedNow);
        expect(
          actual.groups.map((g) => ({
            name: g.name,
            openCount: g.openCount,
            branches: g.branches.map((b) => ({ key: b.root.key, duplicateTitle: b.duplicateTitle })),
          })),
          `layout.groups:${tc.name}`,
        ).toEqual(tc.expectedGroups);
        expect(
          actual.otherBranches.map((b) => ({ key: b.root.key, duplicateTitle: b.duplicateTitle })),
          `layout.other:${tc.name}`,
        ).toEqual(tc.expectedOther);
      }

      const toTeamWorker = (w: {
        id: string;
        name: string;
        engine: string;
        sessionKey?: string;
        role?: string;
        title: string;
        status: string;
        unused?: boolean;
        createdAt?: number;
        updatedAt?: number;
      }): import("./team").CliTeamWorkerView => ({
        id: w.id,
        runId: "run-shared",
        name: w.name,
        engine: w.engine as CliEngine,
        sessionKey: (w.sessionKey as CliSessionKey | undefined) ?? null,
        cwd: "/work/shared",
        ...(w.role ? { role: w.role } : {}),
        title: w.title,
        permissions: "full",
        status: w.status as import("./team").CliTeamWorkerStatus,
        ...(w.unused ? { unused: true } : {}),
        createdAt: w.createdAt ?? 0,
        updatedAt: w.updatedAt ?? 0,
      });

      for (const tc of layoutCases.layoutDBrief) {
        const s = session({
          ...("brief" in tc.session && tc.session.brief ? { brief: tc.session.brief } : {}),
          ...("briefKind" in tc.session && tc.session.briefKind ? { briefKind: tc.session.briefKind as CliBriefKind } : {}),
          ...("lastSummary" in tc.session && tc.session.lastSummary ? { lastSummary: tc.session.lastSummary } : {}),
        });
        const actual = resolveLayoutDBrief({
          session: s,
          title: tc.title,
          progressText: "progressText" in tc ? tc.progressText : undefined,
          attentionError: "attentionError" in tc ? tc.attentionError : undefined,
          attentionPhase: "attentionPhase" in tc ? (tc.attentionPhase as CliAttentionView["phase"]) : undefined,
          teamWorkers: "teamWorkers" in tc && tc.teamWorkers ? tc.teamWorkers.map(toTeamWorker) : undefined,
        });
        expect(actual ?? null, `layoutDBrief:${tc.name}`).toEqual(tc.expected);
      }

      for (const tc of layoutCases.activeTeamWorkerBrief) {
        const pendingMap = "pending" in tc && tc.pending
          ? new Map<string, number>(Object.entries(tc.pending))
          : undefined;
        const actual = resolveActiveTeamWorkerBrief(
          tc.workers.map(toTeamWorker),
          pendingMap ? { pending: pendingMap } : undefined,
        );
        expect(actual ?? null, `activeTeamWorkerBrief:${tc.name}`).toEqual(tc.expected);
        if (actual) {
          expect(actual.text.length, `activeTeamWorkerBrief.utf16:${tc.name}`).toBeLessThanOrEqual(120);
        }
      }

      for (const tc of layoutCases.hoverCard) {
        const s = session({
          engine: tc.session.engine as CliEngine,
          state: ("state" in tc.session && tc.session.state ? tc.session.state : "idle") as CliSessionState,
          ...("brief" in tc.session && tc.session.brief ? { brief: tc.session.brief } : {}),
          ...("briefKind" in tc.session && tc.session.briefKind ? { briefKind: tc.session.briefKind as CliBriefKind } : {}),
          ...("lastSummary" in tc.session && tc.session.lastSummary ? { lastSummary: tc.session.lastSummary } : {}),
        });
        const attentionView: CliAttentionView | undefined = "attention" in tc && tc.attention
          ? makeAttention(
            tc.attention.key as CliSessionKey,
            tc.attention.phase as CliAttentionView["phase"],
            tc.attention.dispatch
              ? {
                dispatch: {
                  id: tc.attention.dispatch.id,
                  botId: tc.attention.dispatch.botId,
                  title: tc.attention.dispatch.title,
                  status: tc.attention.dispatch.status as NonNullable<CliAttentionView["dispatch"]>["status"],
                  reworkCount: 0,
                  question: tc.attention.dispatch.question,
                  doneWhen: [],
                },
              }
              : {},
          )
          : undefined;
        const actual = buildHoverCardModel({
          session: s,
          title: tc.title,
          place: "place" in tc ? tc.place : undefined,
          timeText: "timeText" in tc ? tc.timeText : undefined,
          progress: "progress" in tc && tc.progress
            ? {
              statusLabel: "statusLabel" in tc.progress ? tc.progress.statusLabel : undefined,
              separator: "separator" in tc.progress ? (tc.progress.separator as "colon" | "dot" | undefined) : undefined,
              text: "text" in tc.progress ? tc.progress.text : undefined,
            }
            : undefined,
          waitingLine: "waitingLine" in tc ? tc.waitingLine : undefined,
          attention: attentionView,
          teamWorkers: "teamWorkers" in tc && tc.teamWorkers ? tc.teamWorkers.map(toTeamWorker) : undefined,
          childSessions: "childSessions" in tc && tc.childSessions
            ? tc.childSessions.map((c) => ({ key: c.key, title: c.title, state: c.state as CliSessionState }))
            : undefined,
          useActiveWorkerBrief: Boolean("useActiveWorkerBrief" in tc && tc.useActiveWorkerBrief),
        });
        expect(actual, `hoverCard:${tc.name}`).toEqual(tc.expected);
      }

      for (const tc of layoutCases.visibleOverview) {
        const flagsByKey = new Map<string, { waiting: boolean; live: boolean; unread: boolean; isError: boolean; isOpen: boolean }>();
        const outline = tc.sessions.map((row) => {
          const key = row.key as CliSessionKey;
          flagsByKey.set(key, {
            waiting: Boolean("waiting" in row && row.waiting),
            live: Boolean("live" in row && row.live),
            unread: Boolean("unread" in row && row.unread),
            isError: Boolean("isError" in row && row.isError),
            isOpen: Boolean("isOpen" in row && row.isOpen),
          });
          const s = session({
            key,
            nativeId: row.nativeId,
            title: row.title,
            state: ("state" in row && typeof row.state === "string" ? row.state : "idle") as CliSessionState,
            lastActivityAt: row.lastActivityAt,
            ...("projectName" in row && typeof row.projectName === "string" ? { projectName: row.projectName } : {}),
            ...("repoRoot" in row && typeof row.repoRoot === "string" ? { repoRoot: row.repoRoot } : {}),
            ...("brief" in row && typeof row.brief === "string" ? { brief: row.brief } : {}),
            ...("briefKind" in row && typeof row.briefKind === "string" ? { briefKind: row.briefKind as CliBriefKind } : {}),
          });
          return {
            session: s,
            depth: "depth" in row && typeof row.depth === "number" ? row.depth : 0,
            childCount: "childCount" in row && typeof row.childCount === "number" ? row.childCount : 0,
            guides: [] as number[],
          };
        });
        const allowRepoFallback = "allowRepoFallback" in tc && typeof tc.allowRepoFallback === "boolean"
          ? tc.allowRepoFallback
          : usesLegacyRepoProjectFallback(outline.map((entry) => entry.session));
        const layout = buildProjectOverviewLayout(outline, {
          isWaiting: (_root, entries) => entries.some((e) => flagsByKey.get(e.session.key)?.waiting),
          isLive: (_root, entries) => entries.some((e) => flagsByKey.get(e.session.key)?.live),
          isUnread: (root) => Boolean(flagsByKey.get(root.key)?.unread),
          isError: (root) => Boolean(flagsByKey.get(root.key)?.isError),
          isOpen: (root) => Boolean(flagsByKey.get(root.key)?.isOpen),
          titleOf: (root) => root.title,
          allowRepoFallback,
          now: tc.now,
        });
        const expandedSet = new Set(tc.expandedKeys);
        const expandedSnapshot = [...expandedSet];
        const actual = resolveVisibleOverview(layout, {
          expandedKeys: expandedSet,
          showAll: tc.showAll,
          selectedKey: tc.selectedKey as CliSessionKey | null,
          allowRepoFallback,
        });
        // Selection never mutates expandedKeys.
        expect([...expandedSet], `visibleOverview.expandedKeysImmutable:${tc.name}`).toEqual(expandedSnapshot);
        // No duplicate keys across visibleBranches.
        const visibleRootKeys = actual.visibleBranches.map((b) => b.root.key);
        expect(new Set(visibleRootKeys).size, `visibleOverview.noDuplicates:${tc.name}`).toBe(visibleRootKeys.length);

        const projected = {
          nowKeys: actual.nowBranches.map((b) => b.root.key),
          groups: actual.groups.map((g) => ({
            key: g.group.key,
            primaryKeys: g.primaryBranches.map((b) => b.root.key),
            expandedKeys: g.expandedBranches.map((b) => b.root.key),
            visibleKeys: g.visibleBranches.map((b) => b.root.key),
            foldedCount: g.foldedCount,
            expanded: g.expanded,
            showFoldToggle: g.showFoldToggle,
          })),
          other: {
            primaryKeys: actual.other.primaryBranches.map((b) => b.root.key),
            expandedKeys: actual.other.expandedBranches.map((b) => b.root.key),
            visibleKeys: actual.other.visibleBranches.map((b) => b.root.key),
            foldedCount: actual.other.foldedCount,
            expanded: actual.other.expanded,
            showFoldToggle: actual.other.showFoldToggle,
          },
          visibleKeys: visibleRootKeys,
          visibleEntryKeys: actual.visibleBranches.flatMap((b) => b.entries.map((e) => e.session.key)),
        };
        expect(projected, `visibleOverview:${tc.name}`).toEqual(tc.expected);
      }
    });

    it("gates repoRoot fallback strictly on legacy Core detection", () => {
      const named = session({ nativeId: "n1", projectName: "DemoApp", repoRoot: "/work/demo-app" });
      const tempRepo = session({ nativeId: "t1", repoRoot: "/var/folders/aa/bb/T/run-1/work" });
      const blankName = session({ nativeId: "b1", projectName: "   ", repoRoot: "/work/legacy-repo" });

      expect(usesLegacyRepoProjectFallback([tempRepo, blankName])).toBe(true);
      expect(usesLegacyRepoProjectFallback([named, tempRepo])).toBe(false);
      expect(fallbackRepoProjectName(tempRepo, false)).toBeUndefined();
      expect(fallbackRepoProjectName(tempRepo, true)).toBe("work");
      expect(fallbackRepoProjectName(named, false)).toBe("DemoApp");
      expect(fallbackRepoProjectName(named, true)).toBe("DemoApp");
    });
  });
});
