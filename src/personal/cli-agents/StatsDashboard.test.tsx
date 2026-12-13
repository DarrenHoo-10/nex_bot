// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";
import type { CliStatsOverviewResponse } from "../../../shared/cli-stats";
import { fetchStatsOverview, fetchStatsQuotas, fetchStatsSkills } from "./api";
import { useWorkspaceTelemetry } from "./composer-telemetry";
import { StatsCacheContext, useStatsCache } from "./stats-cache";
import { StatsDashboard } from "./StatsDashboard";

vi.mock("./api", () => ({
  fetchStatsOverview: vi.fn(), fetchStatsModels: vi.fn(), fetchStatsQuotas: vi.fn(), fetchStatsSkills: vi.fn(),
  cliErrorText: () => "统计数据加载失败",
}));

const overview: CliStatsOverviewResponse = {
  configured: true, period: "today", calendar: [], devices: [], availableAgents: ["agent-a"], availableModels: [],
  trendUnavailable: true,
  summary: {
    totalTokens: 100_000, inputTokens: 80_000, outputTokens: 20_000, cacheReadTokens: 0, cacheWriteTokens: 0,
    reasoningTokens: 0, cacheHitRate: { value: 0, coverage: "exact" }, outputTps: { value: 52, p99: 92, coverage: "partial" },
    estimatedCosts: [{ currency: "USD", amount: "1.25", coverage: "partial" }],
    activeTimeMs: 0, activeDays: 0, currentStreakDays: 0, longestStreakDays: 0, sessionCount: 0, childSessionCount: 0,
    modelRequestCount: 0, toolCallCount: 0, skillUseCount: 0, codeAddedLines: 0, codeRemovedLines: 0, codeFileTouchCount: 0,
  },
};

function deferOverview() {
  let resolve!: (data: CliStatsOverviewResponse) => void;
  vi.mocked(fetchStatsOverview).mockReturnValueOnce(new Promise((done) => { resolve = done; }));
  return (data: CliStatsOverviewResponse) => resolve(data);
}

function Composer() {
  useWorkspaceTelemetry(true);
  return null;
}

function Workspace({ scope, children }: { scope: string; children: React.ReactNode }) {
  const cache = useStatsCache(scope);
  return <StatsCacheContext.Provider value={cache}>{children}</StatsCacheContext.Provider>;
}

async function mount(start: "dashboard" | "composer" = "dashboard") {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const host = document.createElement("div");
  document.body.appendChild(host);
  const root = createRoot(host);
  const show = (child: React.ReactNode, scope = "first") => act(async () => {
    root.render(<Workspace scope={scope}>{child}</Workspace>);
  });
  const render = (focusDate?: string) => show(<StatsDashboard focusDate={focusDate} />);
  const click = (selector: string) => act(async () => host.querySelector<HTMLButtonElement>(selector)!.click());
  if (start === "composer") await show(<Composer />);
  else await render();
  return {
    host, render, click, leave: () => show(null),
    switchWorkspace: () => show(<StatsDashboard key="second" />, "second"),
    async dispose() { await act(async () => root.unmount()); host.remove(); },
  };
}

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

const complete = { ...overview, trendUnavailable: false, trendPoints: [] };
const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });

it("shares the composer's in-flight today request and reopens on today after viewing a specific day", async () => {
  const finish = deferOverview();
  vi.mocked(fetchStatsQuotas).mockResolvedValue({ configured: true, devices: [] });
  const { host, render, click, leave, dispose } = await mount("composer");
  try {
    await render();
    expect(fetchStatsOverview).toHaveBeenCalledTimes(1);
    expect(vi.mocked(fetchStatsOverview).mock.calls[0][0]?.range).toBe("today");
    await act(async () => finish(complete));
    expect(host.textContent).toContain("$1.25");
    await click('[role="tab"][aria-label="配额监控"]');
    expect(fetchStatsQuotas).toHaveBeenCalledTimes(1);
    await leave();
    vi.mocked(fetchStatsOverview).mockResolvedValueOnce({ ...complete, period: "custom", summary: undefined });
    await render("2026-12-01");
    expect(vi.mocked(fetchStatsOverview).mock.calls[1][0]).toMatchObject({ range: "custom", from: "2026-12-01", to: "2026-12-01" });
    expect(host.textContent).not.toContain("$1.25");
    await leave();
    await render();
    expect(host.querySelector('.na-stats-range [aria-pressed="true"]')?.textContent).toBe("今日");
    expect(host.textContent).toContain("$1.25");
    expect(fetchStatsOverview).toHaveBeenCalledTimes(2);
  } finally { await dispose(); }
});

it("switches from touch inspection to keyboard navigation and clears pointer focus on blur", async () => {
  const point = {
    inputTokens: 80, outputTokens: 20, cacheReadTokens: 0, totalTokens: 100,
    cacheHitRate: { value: 0, coverage: "exact" as const }, outputTps: { value: 52, coverage: "exact" as const },
  };
  vi.mocked(fetchStatsOverview).mockResolvedValueOnce({ ...complete, trendPoints: [
    { ...point, bucket: "2026-12-12 10:00" }, { ...point, bucket: "2026-12-12 11:00" },
  ] });
  const { host, dispose } = await mount();
  try {
    const chart = host.querySelector<SVGSVGElement>('.na-traj-svg[role="slider"]')!;
    Object.defineProperty(chart, "getScreenCTM", { value: () => ({ a: 1, inverse: () => ({}) }) });
    vi.stubGlobal("DOMPoint", class {
      constructor(readonly x: number) {}
      matrixTransform() { return this; }
    });
    const tap = () => act(async () => {
      chart.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, pointerType: "touch", clientX: 300 }));
    });
    await tap();
    expect(chart.hasAttribute("data-pointer-focus")).toBe(true);
    expect(chart.getAttribute("aria-valuetext")).toContain("11:00");
    await act(async () => { chart.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "ArrowLeft" })); });
    expect(chart.hasAttribute("data-pointer-focus")).toBe(false);
    expect(chart.getAttribute("aria-valuetext")).toContain("10:00");
    await tap();
    await act(async () => chart.blur());
    expect(chart.hasAttribute("data-pointer-focus")).toBe(false);
  } finally { await dispose(); }
});

it("keeps the quota alias editable locally and separates the status from the account button", async () => {
  const accountId = "abcd1234example";
  const key = `nexagent.quotaAlias.${accountId}`;
  vi.mocked(fetchStatsOverview).mockResolvedValueOnce(complete);
  vi.mocked(fetchStatsQuotas).mockResolvedValueOnce({ configured: true, devices: [{
    installationId: "test", osType: "test", agents: [{
      accountId, harnessId: "agy", status: "ready", observedAt: new Date().toISOString(), plan: "Pro",
      windows: [{ label: "5h", windowMinutes: 300, usedPercent: 25, pace: "ok" }],
    }],
  }] });
  const { host, click, dispose } = await mount();
  try {
    await click('[role="tab"][aria-label="配额监控"]');
    expect(host.querySelector(".na-quota-name")?.textContent).toBe("账号 ABCD1234");
    expect(host.querySelector(".na-quota-status")?.textContent).toContain("正常");
    expect(host.querySelector('[role="meter"]')?.getAttribute("aria-valuetext")).toBe("剩余 75%");
    await click(".na-quota-name");
    host.querySelector<HTMLInputElement>('input[name="alias"]')!.value = "工作账号";
    await click('[aria-label="保存备注"]');
    expect(localStorage.getItem(key)).toBe("工作账号");
    expect(host.querySelector(".na-quota-identity")?.textContent).toBe("工作账号");
    expect(host.querySelector(".na-quota-name small")?.textContent).toBe("ABCD1234");
    expect(fetchStatsQuotas).toHaveBeenCalledTimes(1);
  } finally { localStorage.removeItem(key); await dispose(); }
});

it("refreshes a stale snapshot in place, backs off on error and allows an immediate manual retry", async () => {
  vi.useFakeTimers({ now: Date.parse("2026-12-02T06:00:00Z") });
  vi.mocked(fetchStatsOverview).mockResolvedValueOnce(complete);
  const finish = deferOverview();
  const { host, click, leave, render, dispose } = await mount();
  try {
    await advance(299_999);
    expect(fetchStatsOverview).toHaveBeenCalledTimes(1);
    await advance(1);
    expect(fetchStatsOverview).toHaveBeenCalledTimes(2);
    expect(host.querySelector('[role="tabpanel"]')?.getAttribute("aria-busy")).toBe("true");
    expect(host.textContent).toContain("$1.25");
    await act(async () => finish({ ...complete, summary: undefined, error: "统计服务暂时不可用" }));
    expect(host.textContent).toContain("刷新失败");
    expect(host.textContent).toContain("$1.25");
    await leave();
    await render();
    expect(fetchStatsOverview).toHaveBeenCalledTimes(2);
    vi.mocked(fetchStatsOverview).mockResolvedValueOnce(complete);
    await click('[aria-label="刷新统计"]');
    expect(fetchStatsOverview).toHaveBeenCalledTimes(3);
    expect(host.textContent).not.toContain("刷新失败");
  } finally { await dispose(); }
});

it("pauses polling while hidden or unmounted and refreshes only the visible quota tab every minute", async () => {
  vi.useFakeTimers({ now: Date.parse("2026-12-02T06:00:00Z") });
  const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(false);
  const visibility = (value: boolean) => act(async () => {
    hidden.mockReturnValue(value);
    document.dispatchEvent(new Event("visibilitychange"));
  });
  vi.mocked(fetchStatsOverview).mockResolvedValue(complete);
  vi.mocked(fetchStatsQuotas).mockResolvedValue({ configured: true, devices: [] });
  const { click, render, leave, dispose } = await mount();
  try {
    await click('[role="tab"][aria-label="配额监控"]');
    await advance(59_999);
    expect(fetchStatsQuotas).toHaveBeenCalledTimes(1);
    await advance(1);
    expect(fetchStatsQuotas).toHaveBeenCalledTimes(2);
    await visibility(true);
    await advance(360_000);
    expect(fetchStatsQuotas).toHaveBeenCalledTimes(2);
    await visibility(false);
    expect(fetchStatsQuotas).toHaveBeenCalledTimes(3);
    expect(fetchStatsOverview).toHaveBeenCalledTimes(1);
    await leave();
    await advance(360_000);
    expect(fetchStatsQuotas).toHaveBeenCalledTimes(3);
    expect(fetchStatsOverview).toHaveBeenCalledTimes(1);
    await render();
    expect(fetchStatsOverview).toHaveBeenCalledTimes(2);
  } finally { await dispose(); }
});

it("drops yesterday's totals at Shanghai midnight before the new request resolves", async () => {
  vi.useFakeTimers({ now: Date.parse("2026-12-02T15:59:59Z") });
  vi.mocked(fetchStatsOverview).mockResolvedValueOnce(complete);
  const finish = deferOverview();
  const { host, dispose } = await mount();
  try {
    expect(host.textContent).toContain("$1.25");
    await advance(1_200);
    expect(fetchStatsOverview).toHaveBeenCalledTimes(2);
    expect(host.textContent).not.toContain("$1.25");
    await act(async () => finish(complete));
    expect(host.textContent).toContain("$1.25");
  } finally { await dispose(); }
});

it("cancels an old workspace refresh and ignores its late result after switching accounts", async () => {
  vi.mocked(fetchStatsOverview).mockResolvedValueOnce(complete);
  const oldRefresh = deferOverview();
  const newRequest = deferOverview();
  const { host, click, switchWorkspace, dispose } = await mount();
  try {
    await click('[aria-label="刷新统计"]');
    expect(host.textContent).toContain("$1.25");
    await switchWorkspace();
    expect(vi.mocked(fetchStatsOverview).mock.calls[1][1]?.aborted).toBe(true);
    expect(host.textContent).not.toContain("$1.25");
    await act(async () => newRequest({ ...complete, summary: { ...complete.summary!, estimatedCosts: [] } }));
    await act(async () => oldRefresh(complete));
    expect(host.textContent).toContain("总 Tokens");
    expect(host.textContent).not.toContain("$1.25");
  } finally { await dispose(); }
});

it("invalidates other cached tabs on loss of access", async () => {
  vi.mocked(fetchStatsOverview).mockResolvedValueOnce(complete);
  vi.mocked(fetchStatsQuotas).mockRejectedValueOnce(Object.assign(new Error("forbidden"), { status: 403 }));
  const { host, click, dispose } = await mount();
  try {
    expect(host.textContent).toContain("$1.25");
    await click('[role="tab"][aria-label="配额监控"]');
    await click('[role="tab"][aria-label="总览"]');
    expect(host.textContent).not.toContain("$1.25");
    expect(host.querySelector('[role="alert"]')).not.toBeNull();
    expect(fetchStatsOverview).toHaveBeenCalledTimes(1);
  } finally { await dispose(); }
});

it("keeps loading the filter catalogue when switching to Skill during the first overview request", async () => {
  const finish = deferOverview();
  vi.mocked(fetchStatsSkills).mockResolvedValue({ configured: true, period: "today", items: [] });
  const { host, dispose } = await mount();
  try {
    await act(async () => host.querySelector<HTMLButtonElement>('[role="tab"][aria-label="Skill"]')!.click());
    expect(vi.mocked(fetchStatsOverview).mock.calls[0][1]?.aborted).toBe(false);
    await act(async () => finish(overview));
    expect(host.querySelector('[aria-label="按 Agent 筛选"] option[value="agent-a"]')).not.toBeNull();
    expect(host.textContent).toContain("暂无 Skill 调用记录");
  } finally { await dispose(); }
});

it("distinguishes missing trends, partial pricing and legacy TPS, then ignores superseded day results", async () => {
  vi.mocked(fetchStatsOverview).mockResolvedValueOnce(overview);
  const firstDay = deferOverview();
  const secondDay = deferOverview();
  const { host, render, dispose } = await mount();
  try {
    expect(host.textContent).toContain("趋势加载失败");
    expect(host.querySelector(".na-traj-svg")).toBeNull();
    expect(host.textContent).toContain("部分计价");
    expect(host.textContent).not.toContain("中位数");
    expect(host.textContent).not.toContain("均值 52");
    expect(host.textContent).toContain("P99 92");
    await render("2026-12-01");
    expect(host.textContent).not.toContain("$1.25");
    await render("2026-12-02");
    await act(async () => secondDay({ ...overview, trendUnavailable: false, trendPoints: [] }));
    await act(async () => firstDay(overview));
    expect(host.textContent).toContain("当前周期暂无趋势数据");
    expect(host.textContent).not.toContain("趋势加载失败");
  } finally { await dispose(); }
});
