import { useCallback, useEffect, useId, useMemo, useRef, useState, type KeyboardEvent } from "react";
import {
  Activity,
  ArrowDownRight,
  ArrowLeft,
  ArrowUpRight,
  Box,
  CalendarDays,
  ChevronLeft,
  ChevronRight,
  Cpu,
  Gauge,
  Monitor,
  Pencil,
  Check,
  SlidersHorizontal,
  RefreshCw,
  Sparkles,
  Trophy,
  X,
} from "lucide-react";
import type { CliDeviceView } from "../../../shared/cli-agents";
import { isFreshQuotaSample, quotaHarnessAccounts } from "../../../shared/cli-stats";
import type {
  CliStatsBreakdownItem,
  CliStatsDeviceOption,
  CliStatsEstimatedCost,
  CliStatsHourlyDistribution,
  CliStatsMetric,
  CliStatsOverviewResponse,
  CliStatsQuotaAccount,
  CliStatsQuotasResponse,
  CliStatsSkillsResponse,
} from "../../../shared/cli-stats";
import type { CliStatsQuery } from "./api";
import { useStatsCache, useStatsRequest, type ModelsSnapshot } from "./stats-cache";
import { HarnessMark } from "./tokendance/HarnessMark";
import { formatQuotaTime, quotaAlias, quotaAliasKey, QUOTA_STATUS_LABELS } from "./quota-display";
import { AGENT_LABEL } from "./session-model";
import { TokenActivityCalendar, useStatsToday } from "./TokenActivityCalendar";
import { InsightCards } from "./InsightCards";
import { StatsFilterSelect, type StatsFilterOption } from "./StatsFilterSelect";
import { SortHeader, useSortedRows, type SortValue } from "../ui/records-table";
import {
  AgentShareCard,
  DeviceSyncCard,
  InteractiveModelsTrendChart,
  ModelShareCard,
  TokenTrajectoryCard,
  TopSkillsCard,
  type ModelsTrendView,
} from "./StatsTrajectoryCharts";

const STATS_TABS = [
  { id: "overview", label: "总览", short: "总览", icon: Activity },
  { id: "models", label: "模型与效率", short: "模型", icon: Cpu },
  { id: "quotas", label: "配额监控", short: "配额", icon: Gauge },
  { id: "skills", label: "Skill", short: "Skill", icon: Sparkles },
] as const;
type StatsTab = (typeof STATS_TABS)[number]["id"];
type StatsRange = "today" | "7d" | "30d" | "90d" | "all";

export interface StatsDashboardProps {
  devices?: readonly CliDeviceView[];
  embedded?: boolean;
  active?: boolean;
  /** Optional YYYY-MM-DD date deep-link (e.g. clicking a day in the New Session heatmap). */
  focusDate?: string | null;
  /** Monotonic counter so re-clicking the same date re-applies the daily detail view. */
  focusNonce?: number;
  onBack?(): void;
}

const WEEKDAY_NAMES = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"] as const;

function isYmd(value?: string | null): value is string {
  return Boolean(value && /^\d{4}-\d{2}-\d{2}$/.test(value));
}

function shiftYmd(date: string, deltaDays: number): string {
  const [y, m, d] = date.split("-").map(Number);
  const next = new Date(Date.UTC(y, m - 1, d + deltaDays));
  return `${next.getUTCFullYear()}-${String(next.getUTCMonth() + 1).padStart(2, "0")}-${String(next.getUTCDate()).padStart(2, "0")}`;
}

function formatDatePill(date: string, today: string): string {
  const [y, m, d] = date.split("-").map(Number);
  const weekday = WEEKDAY_NAMES[new Date(Date.UTC(y, m - 1, d)).getUTCDay()] ?? "";
  const sameYear = today.startsWith(`${y}-`);
  const base = sameYear ? `${m}月${d}日 ${weekday}` : `${y}年${m}月${d}日 ${weekday}`;
  return date === today ? `${base} · 今天` : base;
}

const RANGES: readonly { id: StatsRange; label: string }[] = [
  { id: "today", label: "今日" },
  { id: "7d", label: "7 天" },
  { id: "30d", label: "30 天" },
  { id: "90d", label: "90 天" },
  { id: "all", label: "全部" },
];

function formatTokens(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return "0";
  if (n >= 1e9) return `${(n / 1e9).toFixed(2)}B`;
  if (n >= 1e6) return `${(n / 1e6).toFixed(n >= 1e7 ? 1 : 2)}M`;
  if (n >= 1e3) return `${(n / 1e3).toFixed(1)}K`;
  return Math.round(n).toLocaleString();
}

function formatTpsNumber(v?: number | null): string {
  if (v === undefined || v === null || !Number.isFinite(v) || v < 0) return "--";
  return v >= 100 ? v.toFixed(0) : v.toFixed(1);
}

function formatTps(metric: CliStatsMetric<number>): string {
  return formatTpsNumber(metric.p50 ?? metric.value ?? metric.mean);
}

function tpsDetails(metric: CliStatsMetric<number>, includeMedian = false) {
  return [
    includeMedian && metric.p50 != null && `中位 ${formatTpsNumber(metric.p50)}`,
    metric.mean != null && `均值 ${formatTpsNumber(metric.mean)}`,
    metric.p99 != null && `P99 ${formatTpsNumber(metric.p99)}`,
  ].filter(Boolean).join(" · ");
}

function formatTpsDistPair(metric?: CliStatsMetric<number>): string {
  if (!metric) return "-- / --";
  return `${formatTpsNumber(metric.mean)} / ${formatTpsNumber(metric.p99)}`;
}

function formatDecimal(metric?: CliStatsMetric<number>): string {
  if (!metric || metric.value === null || !Number.isFinite(metric.value)) return "--";
  return metric.value >= 100 ? Math.round(metric.value).toLocaleString() : metric.value.toFixed(1);
}

function formatRatePercent(metric?: CliStatsMetric<number>): string {
  if (!metric || metric.value === null || !Number.isFinite(metric.value)) return "--";
  const pct = metric.value <= 1 ? metric.value * 100 : metric.value;
  return `${pct.toFixed(1)}%`;
}

function rateToPercent(metric?: CliStatsMetric<number>): number {
  if (!metric || metric.value === null || !Number.isFinite(metric.value)) return 0;
  const pct = metric.value <= 1 ? metric.value * 100 : metric.value;
  return Math.max(0, Math.min(100, pct));
}

function formatShare(share: number): string {
  if (!Number.isFinite(share) || share <= 0) return "0%";
  const pct = share <= 1 ? share * 100 : share;
  return `${pct.toFixed(1)}%`;
}

function formatDurationMs(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return "0m";
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const sec = Math.round(ms / 1000);
  if (sec < 60) return `${sec}s`;
  const min = Math.floor(sec / 60);
  if (min < 60) return `${min}m`;
  const hr = Math.floor(min / 60);
  const remMin = min % 60;
  return remMin > 0 ? `${hr}h ${remMin}m` : `${hr}h`;
}

function hasPartialPricing(costs?: readonly CliStatsEstimatedCost[]) {
  return costs?.some((cost) => cost.coverage === "partial") ?? false;
}

function formatCost(costs?: readonly CliStatsEstimatedCost[], markPartial = true): string {
  if (!costs?.length) return "--";
  const parts = costs
    .map((c) => {
      const amount = Number(c.amount);
      if (!Number.isFinite(amount)) return null;
      const sym = c.currency === "USD" ? "$" : c.currency === "CNY" ? "¥" : `${c.currency} `;
      return `${sym}${amount >= 100 ? amount.toFixed(0) : amount.toFixed(2)}`;
    })
    .filter((item): item is string => item !== null);
  if (!parts.length) return "--";
  return parts.join(" + ") + (markPartial && hasPartialPricing(costs) ? "（部分计价）" : "");
}

function formatWatermarkDate(iso?: string | null): string {
  if (!iso) return "";
  const match = iso.match(/(\d{4})-(\d{2})-(\d{2})/);
  return match ? `${match[2]}.${match[3]}` : "";
}

const QUOTA_HARNESS_NAMES: Record<string, string> = {
  antigravity: AGENT_LABEL.agy, "claude-code": AGENT_LABEL.claude, codex: AGENT_LABEL.codex, zcode: AGENT_LABEL.zcode, pi: AGENT_LABEL.pi,
};

function quotaWindowLabel(label: string, minutes: number): string {
  const lower = label.toLowerCase();
  if (lower === "five_hour" || lower === "5h" || minutes === 300) return "5 小时窗口";
  if (lower === "weekly" || lower === "7d" || minutes === 10080) return "每周窗口";
  if (lower === "daily" || lower === "24h" || minutes === 1440) return "每日窗口";
  return label || `${minutes}m`;
}

const CYCLE_PACE_LABELS = { ahead: "用量快于时间进度", behind: "用量慢于时间进度" };

function deviceLabel(dev: CliStatsDeviceOption): string {
  const base = dev.deviceName?.trim() || `${dev.osType} (${dev.installationId.slice(0, 6)})`;
  return dev.online === false ? `${base} · 离线` : base;
}

export function StatsDashboard({ devices: coreDevices, embedded = false, active = true, focusDate, focusNonce = 0, onBack }: StatsDashboardProps) {
  const id = useId();
  const rootRef = useRef<HTMLElement>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const shanghaiToday = useStatsToday();
  const [tab, setTab] = useState<StatsTab>("overview");
  const [range, setRange] = useState<StatsRange>("today");
  const [selectedDate, setSelectedDate] = useState<string | null>(() => (isYmd(focusDate) ? focusDate : null));
  const [deviceFilter, setDeviceFilter] = useState("");
  const [agentFilter, setAgentFilter] = useState("");
  const [modelFilter, setModelFilter] = useState("");
  const [filtersOpen, setFiltersOpen] = useState(false);
  const [trendView, setTrendView] = useState<ModelsTrendView>("by_model");
  const cache = useStatsCache();

  const scrollToTop = useCallback(() => {
    scrollRef.current?.scrollTo({ top: 0 });
    const hostScroll = rootRef.current?.closest(".preferences-page");
    if (hostScroll instanceof HTMLElement) hostScroll.scrollTo({ top: 0 });
  }, []);

  useEffect(() => {
    if (!isYmd(focusDate)) return;
    setSelectedDate(focusDate);
    setTab("overview");
    setFiltersOpen(false);
    scrollToTop();
  }, [focusDate, focusNonce, scrollToTop]);

  const selectCalendarDate = useCallback((date: string) => {
    if (!isYmd(date)) return;
    setSelectedDate(date);
    scrollToTop();
  }, [scrollToTop]);

  // The overview is also the shared filter catalogue. Let the first request
  // finish even if the user goes straight to Models or Skills.
  const [options, setOptions] = useState<Pick<CliStatsOverviewResponse, "devices" | "availableAgents" | "availableModels">>();
  const deviceOptions = useMemo<CliStatsDeviceOption[]>(() => {
    if (options?.devices.length) return options.devices;
    return (coreDevices ?? []).map((d) => ({
      installationId: d.id,
      deviceId: d.id,
      deviceName: d.name,
      osType: "",
      online: d.online,
    }));
  }, [options?.devices, coreDevices]);

  const usesModel = tab === "overview" || tab === "models";
  const selectedDevice = deviceFilter ? deviceOptions.find((d) => d.deviceId === deviceFilter || d.installationId === deviceFilter) : undefined;
  const deviceId = selectedDevice?.deviceId || undefined;
  const installationId = deviceId ? undefined : selectedDevice?.installationId || deviceFilter || undefined;
  const queryFilter = useMemo<CliStatsQuery>(() => ({
    range: selectedDate ? "custom" : range,
    from: selectedDate || undefined,
    to: selectedDate || undefined,
    deviceId, installationId,
    agent: agentFilter || undefined,
    model: modelFilter || undefined,
    tzOffsetMinutes: -new Date().getTimezoneOffset(),
  }), [selectedDate, range, deviceId, installationId, agentFilter, modelFilter, shanghaiToday]);

  const modelsTrendMode = trendView === "by_harness" ? "by_harness" : "by_model";
  const modelQuery = useMemo<CliStatsQuery>(() => ({ ...queryFilter, mode: modelsTrendMode }), [queryFilter, modelsTrendMode]);
  const skillQuery = useMemo(() => ({ ...queryFilter, model: undefined, tzOffsetMinutes: undefined }), [queryFilter]);
  const overview = useStatsRequest(cache.overview, active && (tab === "overview" || (!options && tab !== "quotas")), shanghaiToday, queryFilter);
  const models = useStatsRequest(cache.models, active && tab === "models", shanghaiToday, modelQuery);
  const quotas = useStatsRequest(cache.quotas, active && tab === "quotas", shanghaiToday);
  const skills = useStatsRequest(cache.skills, active && tab === "skills", shanghaiToday, skillQuery);
  const { data: response, loading, error, updatedAt, refresh } = { overview, models, quotas, skills }[tab];
  useEffect(() => {
    const data = overview.data;
    if (!data?.configured || data.error) {
      if (data?.configured === false || overview.denied) setOptions(undefined);
      return;
    }
    setOptions({
      devices: data.devices,
      availableAgents: data.availableAgents.length ? data.availableAgents : data.agents?.map((agent) => agent.key) ?? [],
      availableModels: data.availableModels.length ? data.availableModels : data.models?.map((model) => model.key) ?? [],
    });
  }, [overview.data, overview.denied]);
  const availableAgents = options?.availableAgents.length ? options.availableAgents : models.data?.agents.map((a) => a.key) ?? [];
  const availableModels = options?.availableModels.length ? options.availableModels : models.data?.models.map((m) => m.key) ?? [];
  const showDevice = deviceOptions.length > 0 || Boolean(deviceFilter);
  const showAgent = availableAgents.length > 0 || Boolean(agentFilter);
  const showModel = usesModel && (availableModels.length > 0 || Boolean(modelFilter));
  const filterCount = Number(Boolean(deviceFilter)) + Number(Boolean(agentFilter)) + Number(usesModel && Boolean(modelFilter));

  const resetFilters = () => {
    setDeviceFilter("");
    setAgentFilter("");
    if (usesModel) setModelFilter("");
  };

  const selectModel = (model: string) => {
    setModelFilter(model);
    scrollToTop();
  };

  const selectTab = (next: StatsTab) => {
    setTab(next);
    setFiltersOpen(false);
    scrollToTop();
  };

  const handleTabKey = (event: KeyboardEvent<HTMLButtonElement>, index: number) => {
    const last = STATS_TABS.length - 1;
    if (event.altKey || event.ctrlKey || event.metaKey) return;
    const byKey: Partial<Record<string, number>> = { ArrowRight: (index + 1) % STATS_TABS.length, ArrowLeft: (index + last) % STATS_TABS.length, Home: 0, End: last };
    const target = byKey[event.key];
    if (target === undefined) return;
    event.preventDefault();
    const next = STATS_TABS[target].id;
    selectTab(next);
    document.getElementById(`${id}-${next}`)?.focus();
  };

  return (
    <section ref={rootRef} className={`na-stats${embedded ? " is-embedded" : ""}`} aria-label="用量统计">
      <header className="na-stats-head">
        <div className="na-stats-title-row">
          {!embedded && onBack ? (
            <button
              type="button"
              className="icon-button na-stats-back"
              aria-label="返回会话目录"
              onClick={onBack}
            >
              <ArrowLeft size={16} />
            </button>
          ) : null}
          <h2>用量统计</h2>
        </div>
        <div className="na-stats-tabbar">
          <nav className="na-stats-tabs" role="tablist" aria-label="统计分类">
            {STATS_TABS.map(({ id: key, label, short, icon: Icon }, index) => (
              <button key={key} id={`${id}-${key}`} type="button" role="tab" aria-selected={tab === key}
                aria-controls={`${id}-panel`} aria-label={label} tabIndex={tab === key ? 0 : -1}
                onClick={() => selectTab(key)} onKeyDown={(event) => handleTabKey(event, index)}>
                <Icon size={14} aria-hidden="true"/>
                <span className="na-stats-tab-full">{label}</span>
                <span className="na-stats-tab-short" aria-hidden="true">{short}</span>
              </button>
            ))}
          </nav>
          <button type="button" className="icon-button na-stats-refresh" aria-label="刷新统计" title="刷新"
            disabled={loading} onClick={refresh}><RefreshCw size={15} className={loading ? "spin" : undefined}/></button>
        </div>
        {tab !== "quotas" && <div className="na-stats-controls">
          <div className="na-stats-seg na-stats-range" role="group" aria-label="时间范围">
            {RANGES.map((item) => (
              <button key={item.id} type="button" aria-pressed={!selectedDate && range === item.id} onClick={() => { setSelectedDate(null); setRange(item.id); }}>{item.label}</button>
            ))}
          </div>
          {selectedDate ? (
            <div className="na-stats-date-pill" role="group" aria-label="单日详情">
              <button type="button" className="na-stats-date-step" aria-label="前一天" onClick={() => selectCalendarDate(shiftYmd(selectedDate, -1))}>
                <ChevronLeft size={13} />
              </button>
              <span className="na-stats-date-label">
                <CalendarDays size={12} aria-hidden="true" />
                <span>{formatDatePill(selectedDate, shanghaiToday)}</span>
              </span>
              <button type="button" className="na-stats-date-step" aria-label="后一天" disabled={selectedDate >= shanghaiToday} onClick={() => selectCalendarDate(shiftYmd(selectedDate, 1))}>
                <ChevronRight size={13} />
              </button>
              <button type="button" className="na-stats-date-clear" aria-label="退出单日视图" onClick={() => setSelectedDate(null)}>
                <X size={12} />
              </button>
            </div>
          ) : null}
          {(showDevice || showAgent || showModel) && <>
            <button type="button" className="na-stats-filter-toggle" aria-expanded={filtersOpen} aria-controls={`${id}-filters`}
              aria-label={filterCount ? `筛选，已选 ${filterCount} 项` : "筛选"} data-applied={filterCount > 0}
              onClick={() => setFiltersOpen(!filtersOpen)}>
              <SlidersHorizontal size={15} aria-hidden="true"/><span>筛选</span>{filterCount > 0 && <b>{filterCount}</b>}
            </button>
            <div id={`${id}-filters`} className="na-stats-filter-fields" data-open={filtersOpen} role="group" aria-label="筛选条件">
              {showDevice && <div className="na-stats-filter-field">
                <span className="na-stats-filter-label">设备</span>
                <StatsFilterSelect
                  title="设备"
                  ariaLabel="按设备筛选"
                  value={deviceFilter}
                  icon={<Monitor size={12} />}
                  options={[
                    { value: "", label: "全部设备" },
                    ...(deviceFilter && !deviceOptions.some((dev) => (dev.deviceId || dev.installationId) === deviceFilter)
                      ? [{ value: deviceFilter, label: deviceFilter }]
                      : []),
                    ...deviceOptions.map((dev): StatsFilterOption => ({
                      value: dev.deviceId || dev.installationId,
                      label: deviceLabel(dev),
                    })),
                  ]}
                  onChange={setDeviceFilter}
                />
              </div>}
              {showAgent && <div className="na-stats-filter-field">
                <span className="na-stats-filter-label">Agent</span>
                <StatsFilterSelect
                  title="Agent"
                  ariaLabel="按 Agent 筛选"
                  value={agentFilter}
                  icon={<Cpu size={12} />}
                  options={[
                    { value: "", label: "全部 Agent" },
                    ...(agentFilter && !availableAgents.includes(agentFilter)
                      ? [{ value: agentFilter, label: agentFilter }]
                      : []),
                    ...availableAgents.map((agent): StatsFilterOption => ({ value: agent, label: agent })),
                  ]}
                  onChange={setAgentFilter}
                />
              </div>}
              {showModel && <div className="na-stats-filter-field">
                <span className="na-stats-filter-label">模型</span>
                <StatsFilterSelect
                  title="模型"
                  ariaLabel="按模型筛选"
                  value={modelFilter}
                  icon={<Box size={12} />}
                  options={[
                    { value: "", label: "全部模型" },
                    ...(modelFilter && !availableModels.includes(modelFilter)
                      ? [{ value: modelFilter, label: modelFilter }]
                      : []),
                    ...availableModels.map((model): StatsFilterOption => ({ value: model, label: model })),
                  ]}
                  onChange={setModelFilter}
                />
              </div>}
              {filterCount > 0 && <button type="button" className="na-stats-reset" onClick={resetFilters} aria-label="清除筛选"><X size={12}/>重置</button>}
            </div>
          </>}
        </div>}
      </header>

      <div ref={scrollRef} className="na-stats-scroll" id={`${id}-panel`} role="tabpanel" aria-labelledby={`${id}-${tab}`} aria-busy={loading}>
        <div className="na-stats-inner">
          {error && response && <div className="na-stats-stale" role="status">
            <span>刷新失败 · 显示 {formatQuotaTime(updatedAt)} 的数据</span>
            <button type="button" className="na-tcal-more" onClick={refresh}>重试</button>
          </div>}
          {response?.configured === false ? (
            <div className="na-stats-empty">
              <strong>统计服务未连接</strong>
              <span>Core 尚未配置 TokenDance 统计通道</span>
            </div>
          ) : error && !response ? (
            <div className="na-stats-empty" role="alert">
              <strong>{error}</strong>
              <button type="button" className="na-tcal-more" onClick={refresh}>
                重试
              </button>
            </div>
          ) : tab === "overview" ? (
            <OverviewTab
              data={overview.data}
              loading={loading}
              selectedDate={selectedDate}
              selectedAgent={agentFilter}
              onRefresh={refresh}
              selectedModel={modelFilter}
              onSelectDate={selectCalendarDate}
              onSelectAgent={(agent) => { setAgentFilter(agent); scrollToTop(); }}
              onSelectModel={selectModel}
              onOpenSkills={() => selectTab("skills")}
            />
          ) : tab === "models" ? (
            <ModelsTab
              data={models.data}
              loading={loading}
              trendView={trendView}
              selectedModel={modelFilter}
              onSelectModel={selectModel}
              onTrendViewChange={setTrendView}
            />
          ) : tab === "quotas" ? (
            <QuotasTab data={quotas.data} loading={loading} />
          ) : (
            <SkillsTab data={skills.data} loading={loading} />
          )}
        </div>
      </div>
    </section>
  );
}

function OverviewTab({
  data,
  loading,
  selectedDate,
  selectedAgent,
  selectedModel,
  onSelectDate,
  onSelectAgent,
  onSelectModel,
  onOpenSkills,
  onRefresh,
}: {
  data: CliStatsOverviewResponse | null;
  loading: boolean;
  selectedDate: string | null;
  selectedAgent: string;
  selectedModel: string;
  onSelectDate(date: string): void;
  onSelectAgent(agent: string): void;
  onSelectModel(model: string): void;
  onOpenSkills(): void;
  onRefresh(): void;
}) {
  const summary = data?.summary;
  if (!summary) {
    return (
      <div className="na-stats-empty" role="status">
        <strong>{loading ? "正在加载统计…" : "暂无统计数据"}</strong>
      </div>
    );
  }

  const cachePct = rateToPercent(summary.cacheHitRate);
  const tpsKnown = summary.outputTps.knownCount ?? 0;
  const savingsText = formatCost(summary.estimatedSavings);
  const speedDetails = tpsDetails(summary.outputTps);
  const inputCtx = summary.inputContextTokens ?? summary.inputTokens;
  const genLines = summary.generatedCodeLines ?? summary.codeAddedLines;
  const activityDetails = [
    summary.userMessageCount != null ? `${summary.userMessageCount.toLocaleString()} 条用户消息` : null,
    summary.activeTimeMs > 0 ? `活跃 ${formatDurationMs(summary.activeTimeMs)}` : null,
  ].filter(Boolean).join(" · ");
  const rank = data.ranking?.rank ?? null;
  const rankDelta = data.ranking?.delta ?? null;
  const watermark = formatWatermarkDate(data.sync?.watermarkAt);

  return (
    <>
      <div className="na-kpi-grid">
        <article className="na-kpi-card">
          <div className="na-kpi-label">总 Tokens</div>
          <div className="na-kpi-value">{formatTokens(summary.totalTokens)}</div>
          <div className="na-kpi-sub">输入上下文 {formatTokens(inputCtx)} · 输出 {formatTokens(summary.outputTokens)}</div>
        </article>
        <article className="na-kpi-card">
          <div className="na-kpi-label">估算费用{hasPartialPricing(summary.estimatedCosts) && " · 部分计价"}</div>
          <div className="na-kpi-value">{formatCost(summary.estimatedCosts, false)}</div>
          <div className="na-kpi-sub">{savingsText !== "--" ? `缓存省 ${savingsText}` : `推理 ${formatTokens(summary.reasoningTokens)}`}</div>
        </article>
        <article className="na-kpi-card">
          <div className="na-kpi-label">
            {summary.outputTps.p50 != null ? "输出速度 · 中位数" : "输出速度"}
          </div>
          <div className="na-kpi-value">{formatTps(summary.outputTps)}<span className="na-kpi-unit">tok/s</span></div>
          <div className="na-kpi-sub">
            {speedDetails && <span>{speedDetails}</span>}
            {tpsKnown > 0 && <span>采样 {tpsKnown.toLocaleString()} 次</span>}
          </div>
        </article>
        <article className="na-kpi-card">
          <div className="na-kpi-label">缓存命中率</div>
          <div className="na-kpi-value">{formatRatePercent(summary.cacheHitRate)}</div>
          <div className="na-kpi-sub">读 {formatTokens(summary.cacheReadTokens)} · 写 {formatTokens(summary.cacheWriteTokens)}</div>
          {summary.cacheHitRate.value != null && <div className="na-kpi-bar"><span style={{ width: `${cachePct}%` }} /></div>}
        </article>
      </div>

      <InsightCards data={data}/>

      <TokenTrajectoryCard points={data.trendPoints ?? []} summary={summary}
        granularity={data.trendGranularity} unavailable={data.trendUnavailable}
        onRetry={onRefresh} loading={loading} />

      <dl className="na-stats-secondary">
        <div><dt>会话与消息</dt>
          <dd>{summary.sessionCount.toLocaleString()} 会话 · {summary.messageCount != null
            ? `${summary.messageCount.toLocaleString()} 消息` : `${summary.modelRequestCount.toLocaleString()} 请求`}</dd>
          {activityDetails && <dd>{activityDetails}</dd>}
        </div>
        <div><dt>代码变更</dt><dd>+{formatTokens(summary.codeAddedLines)} / −{formatTokens(summary.codeRemovedLines)} 行</dd>
          <dd>修改文件 {summary.codeFileTouchCount.toLocaleString()} 次</dd>
        </div>
        {genLines > 0 && summary.tokensPerCodeLine?.value != null && <div>
          <dt>单行代码 Token</dt><dd>{formatDecimal(summary.tokensPerCodeLine)}</dd>
          <dd>总 Token ÷ {genLines.toLocaleString()} 行</dd>
        </div>}
        <div><dt>工具与 Skill</dt><dd>工具 {summary.toolCallCount.toLocaleString()} 次</dd>
          <dd>Skill {summary.skillUseCount.toLocaleString()} 次</dd>
        </div>
      </dl>

      <div className="na-stats-row">
        <AgentShareCard agents={data.agents ?? []} selectedAgent={selectedAgent} onSelectAgent={onSelectAgent} />
        <ModelShareCard models={data.models ?? []} selectedModel={selectedModel} onSelectModel={onSelectModel} />
      </div>
      <HourlyCard distribution={data.hourlyDistribution} />

      <div className="na-stats-row na-stats-row-cal">
        <TokenActivityCalendar
          days={data.calendar}
          streakDays={summary.currentStreakDays}
          longestStreakDays={summary.longestStreakDays}
          activeDays={summary.activeDays}
          selectedDate={selectedDate}
          onSelectDate={onSelectDate}
        />
        <div className="na-stats-side-stack">
          <TopSkillsCard skills={data.topSkills ?? []} onViewAll={onOpenSkills} />
          <DeviceSyncCard sync={data.sync} devices={data.devices} />
        </div>
      </div>
      <div className="na-context-strip">
        <span><Trophy size={13} />社区排名 {rank !== null ? `#${rank}` : "暂未上榜"}
          {rankDelta != null && rankDelta !== 0 && <em className={`na-delta-chip ${rankDelta > 0 ? "is-up" : "is-down"}`}>
            {rankDelta > 0 ? <ArrowUpRight size={11} /> : <ArrowDownRight size={11} />}{Math.abs(rankDelta)}
          </em>}
        </span>
        {watermark && <span>数据截至 {watermark} · UTC+8</span>}
      </div>
    </>
  );
}

function HourlyCard({ distribution }: { distribution?: CliStatsHourlyDistribution }) {
  const [hoveredHour, setHoveredHour] = useState<number | null>(null);
  const samples = distribution?.buckets ?? [];
  const byHour = new Map(samples.map((b) => [b.hour, b]));
  const maxTokens = Math.max(1, ...samples.map((b) => b.totalTokens));
  const totalTokens = samples.reduce((sum, b) => sum + b.totalTokens, 0);
  const peak = distribution?.peakHour;
  const hour = hoveredHour ?? peak;
  const inspected = hour != null ? byHour.get(hour) : undefined;

  return (
    <section className="na-stats-card na-hourly-card">
      <div className="na-stats-card-head">
        <h3>24 小时分布</h3>
        <span className="na-stats-badge na-hourly-peak-badge">
          {peak !== null && peak !== undefined ? `高峰 ${String(peak).padStart(2, "0")}:00` : "暂无高峰"}
        </span>
      </div>

      <div className="na-hourly-readout" aria-live="polite">
        {inspected ? (
          <>
            <span className="na-hourly-readout-time">
              {String(inspected.hour).padStart(2, "0")}:00–{String((inspected.hour + 1) % 24).padStart(2, "0")}:00
            </span>
            <strong>{formatTokens(inspected.totalTokens)} Token</strong>
            {inspected.requestCount > 0 ? <span>· {inspected.requestCount} 次请求</span> : null}
            {formatTps(inspected.outputTps) !== "--" ? <span>· {formatTps(inspected.outputTps)} tok/s</span> : null}
          </>
        ) : (
          <span>{hour != null ? `${String(hour).padStart(2, "0")}:00 · 暂无记录` : samples.length ? `共 ${formatTokens(totalTokens)} Token` : "暂无记录"}</span>
        )}
      </div>

      <div className="na-hourly-chart">
        <div className="na-hourly-plot">
          <div className="na-hourly-guides" aria-hidden="true">
            <span />
            <span />
            <span />
          </div>
          <div className="na-hourly-bars">
            {Array.from({ length: 24 }, (_, hour) => {
              const bucket = byHour.get(hour);
              const pct = bucket ? (bucket.totalTokens / maxTokens) * 100 : 0;
              const isPeak = peak === hour && pct > 0;
              const isHovered = hoveredHour === hour;
              const tps = bucket ? formatTps(bucket.outputTps) : "--";
              const value = bucket ? `${formatTokens(bucket.totalTokens)} Token` : "暂无记录";
              const tip = `${String(hour).padStart(2, "0")}:00 · ${value}${tps !== "--" ? ` · ${tps} tok/s` : ""}`;
              return (
                <button
                  key={hour}
                  type="button"
                  className="na-hour-col"
                  onClick={() => setHoveredHour(hour)}
                  data-peak={isPeak ? "1" : undefined}
                  data-active={isHovered ? "1" : undefined}
                  aria-label={tip}
                  title={tip}
                  onPointerEnter={(e) => { if (e.pointerType === "mouse") setHoveredHour(hour); }}
                  onPointerLeave={(e) => { if (e.pointerType === "mouse") setHoveredHour(null); }}
                  onFocus={() => setHoveredHour(hour)}
                  onBlur={() => setHoveredHour((cur) => (cur === hour ? null : cur))}
                >
                  {bucket && <span
                    className={`na-hour-bar${bucket.totalTokens === 0 ? " is-empty" : ""}`}
                    style={{ height: bucket.totalTokens > 0 ? `${pct}%` : "2px" }}
                  />}
                </button>
              );
            })}
          </div>
        </div>
        <div className="na-hourly-axis" aria-hidden="true">
          <span>00:00</span>
          <span>06:00</span>
          <span>12:00</span>
          <span>18:00</span>
          <span>23:00</span>
        </div>
      </div>
    </section>
  );
}

function ModelsTab({
  data,
  loading,
  trendView,
  selectedModel,
  onSelectModel,
  onTrendViewChange,
}: {
  data: ModelsSnapshot | null;
  loading: boolean;
  trendView: ModelsTrendView;
  selectedModel: string;
  onSelectModel(model: string): void;
  onTrendViewChange(view: ModelsTrendView): void;
}) {
  if (!data) {
    return (
      <div className="na-stats-empty" role="status">
        <strong>{loading ? "正在加载模型统计…" : "暂无模型统计数据"}</strong>
      </div>
    );
  }

  const maxModelTps = Math.max(1, ...data.models.map((item) => item.outputTps.p50 ?? 0));

  return (
    <>
      <section className="na-stats-card">
        <div className="na-stats-card-head">
          <h3>趋势分析</h3>
          <div className="na-stats-seg" role="group" aria-label="趋势维度">
            {(
              [
                ["by_model", "按模型"],
                ["by_harness", "按 Agent"],
                ["tps", "TPS 趋势"],
                ["cache", "缓存命中"],
              ] as const
            ).map(([id, label]) => (
              <button
                key={id}
                type="button"
                aria-pressed={trendView === id}
                onClick={() => onTrendViewChange(id)}
              >
                {label}
              </button>
            ))}
          </div>
        </div>
        <InteractiveModelsTrendChart key={trendView} points={data.trendPoints} breakdown={data.stack} view={trendView} />
      </section>

      <ModelShareCard models={data.models} selectedModel={selectedModel} onSelectModel={onSelectModel} />

      <section className="na-stats-card">
        <div className="na-stats-card-head">
          <h3>模型效率明细</h3>
          <span className="na-stats-badge">{data.models.length} 个模型</span>
        </div>
        {data.models.length ? <ModelTable models={data.models} maxTps={maxModelTps}/> : (
          <div className="na-kpi-sub">暂无模型记录</div>
        )}
      </section>

      <section className="na-stats-card">
        <div className="na-stats-card-head">
          <h3>Agent 分布</h3>
          <span className="na-stats-badge">{data.agents.length} 个 Harness</span>
        </div>
        {data.agents.length ? (
          <div className="na-harness-grid">
            {data.agents.map((agent) => (
              <div key={agent.key} className="na-harness-card">
                <div className="na-harness-card-head">
                  <HarnessMark agentId={agent.key} label={agent.name} size="sm" />
                  <strong title={agent.name}>{agent.name}</strong>
                  <span className="na-stats-badge">{formatShare(agent.share)}</span>
                </div>
                <div className="na-harness-metrics">
                  <span>{formatTokens(agent.totalTokens)} tok</span>
                  <span title={tpsDetails(agent.outputTps, true) || undefined}>
                    TPS {formatTps(agent.outputTps)}
                    {agent.outputTps.p99 !== null && agent.outputTps.p99 !== undefined
                      ? ` · P99 ${formatTpsNumber(agent.outputTps.p99)}`
                      : ""}
                  </span>
                  <span>缓存 {formatRatePercent(agent.cacheHitRate)}</span>
                  <span>{agent.requestCount.toLocaleString()} 次</span>
                </div>
              </div>
            ))}
          </div>
        ) : (
          <div className="na-kpi-sub">暂无 Agent 记录</div>
        )}
      </section>
    </>
  );
}

/** A rough single number for ordering by cost; mixed currencies only need a consistent order. */
const costAmount = (costs?: readonly CliStatsEstimatedCost[]) =>
  costs?.length ? costs.reduce((sum, cost) => sum + (Number(cost.amount) || 0), 0) : undefined;
const MODEL_SORT: Record<"name" | "tps" | "cache" | "tokens" | "share" | "requests" | "cost", (item: CliStatsBreakdownItem) => SortValue> = {
  name: (item) => item.key,
  tps: (item) => item.outputTps.p50 ?? undefined,
  cache: (item) => item.cacheHitRate.value == null ? undefined : rateToPercent(item.cacheHitRate),
  tokens: (item) => item.totalTokens,
  share: (item) => item.share,
  requests: (item) => item.requestCount,
  cost: (item) => costAmount(item.estimatedCosts),
};

/** Costs of all rows, added per currency; partial if any row is. */
function addCosts(models: readonly CliStatsBreakdownItem[]): CliStatsEstimatedCost[] {
  const sums = new Map<string, { amount: number; partial: boolean }>();
  for (const cost of models.flatMap((item) => item.estimatedCosts ?? [])) {
    const amount = Number(cost.amount);
    if (!Number.isFinite(amount)) continue;
    const sum = sums.get(cost.currency) ?? { amount: 0, partial: false };
    sums.set(cost.currency, { amount: sum.amount + amount, partial: sum.partial || cost.coverage === "partial" });
  }
  return [...sums].map(([currency, sum]) => ({ currency, amount: String(sum.amount), coverage: sum.partial ? "partial" : "complete" }));
}

/** Models by efficiency (§9.7): headings sort, a footer adds up tokens, requests and cost. */
function ModelTable({ models, maxTps }: { models: readonly CliStatsBreakdownItem[]; maxTps: number }) {
  const { sorted, sort, toggle } = useSortedRows(models, MODEL_SORT);
  const tokens = models.reduce((sum, item) => sum + item.totalTokens, 0);
  const requests = models.reduce((sum, item) => sum + item.requestCount, 0);
  return (
    <div className="na-table-wrap">
      <table className="na-stats-table na-model-table records-table">
        <thead>
          <tr>
            <SortHeader label="模型" column="name" sort={sort} toggle={toggle}/>
            <SortHeader label="输出速度 (tok/s)" column="tps" sort={sort} toggle={toggle} numeric/>
            <th className="num">均值 / P99</th>
            <SortHeader label="缓存命中率" column="cache" sort={sort} toggle={toggle} numeric/>
            <SortHeader label="总 Tokens" column="tokens" sort={sort} toggle={toggle} numeric/>
            <SortHeader label="占比" column="share" sort={sort} toggle={toggle} numeric/>
            <SortHeader label="请求" column="requests" sort={sort} toggle={toggle} numeric/>
            <SortHeader label="费用" column="cost" sort={sort} toggle={toggle} numeric/>
          </tr>
        </thead>
        <tbody>
          {sorted.map((item) => <ModelRow key={item.key} item={item} maxTps={maxTps}/>)}
        </tbody>
        <tfoot>
          <tr>
            <td>合计 · <strong>{models.length}</strong> 个模型</td>
            <td/><td/><td/>
            <td className="num"><strong>{formatTokens(tokens)}</strong></td>
            <td className="num">{formatShare(models.reduce((sum, item) => sum + item.share, 0))}</td>
            <td className="num"><strong>{requests.toLocaleString()}</strong></td>
            <td className="num"><strong>{formatCost(addCosts(models))}</strong></td>
          </tr>
        </tfoot>
      </table>
    </div>
  );
}

function ModelRow({ item, maxTps }: { item: CliStatsBreakdownItem; maxTps: number }) {
  const tpsVal = item.outputTps.p50 ?? 0;
  const tpsWidth = Math.max(0, (tpsVal / maxTps) * 100);
  const cachePct = rateToPercent(item.cacheHitRate);
  return (
    <tr>
      <td className="na-model-identity">
        <span className="na-model-name" title={item.key}>
          {item.key}
        </span>
      </td>
      <td data-label="输出速度 (tok/s)" className="num">
        <span className="na-mini-bar">
          <span>{item.outputTps.p50 != null ? `中位 ${formatTpsNumber(item.outputTps.p50)}` : formatTps(item.outputTps)}</span>
          {item.outputTps.p50 != null && <span className="na-mini-track">
            <span style={{ width: `${tpsWidth}%`, background: "var(--na-chart-tps)" }} />
          </span>}
        </span>
      </td>
      <td data-label="均值 / P99" className="num na-model-tps-dist">{formatTpsDistPair(item.outputTps)}</td>
      <td data-label="缓存命中率" className="num">
        <span className="na-mini-bar">
          <span>{formatRatePercent(item.cacheHitRate)}</span>
          <span className="na-mini-track">
            <span style={{ width: `${cachePct}%`, background: "var(--na-chart-cache, #0ea5e9)" }} />
          </span>
        </span>
      </td>
      <td data-label="总 Tokens" className="num">{formatTokens(item.totalTokens)}</td>
      <td data-label="占比" className="num">{formatShare(item.share)}</td>
      <td data-label="请求" className="num">{item.requestCount.toLocaleString()}</td>
      <td data-label="费用" className="num">{formatCost(item.estimatedCosts)}</td>
    </tr>
  );
}

function QuotaAccountName({ accountId }: { accountId: string }) {
  // The id is an owner-scoped digest; never associate a note with an unidentified device.
  const key = quotaAliasKey(accountId);
  const [name, setName] = useState(() => quotaAlias(accountId));
  const [editing, setEditing] = useState(false);
  const [failed, setFailed] = useState(false);
  const shortId = accountId.slice(0, 8).toUpperCase();
  const label = name || `账号 ${shortId}`;
  if (!editing) return (
    <button className="na-quota-name" type="button" title="编辑本机备注"
      aria-label={`${label}${name ? ` ${shortId}` : ""}，编辑本机备注`} onClick={() => { setFailed(false); setEditing(true); }}>
      <span className="na-quota-identity">
        <strong>{label}</strong>
        <Pencil size={14} aria-hidden="true" />
      </span>
      {name && <small>{shortId}</small>}
    </button>
  );
  return (
    <form className="na-quota-edit" onKeyDown={(e) => {
      if (e.key === "Escape") { e.stopPropagation(); setEditing(false); }
    }} onSubmit={(e) => {
      e.preventDefault();
      const value = String(new FormData(e.currentTarget).get("alias") ?? "").trim();
      try {
        if (value) localStorage.setItem(key, value);
        else localStorage.removeItem(key);
        setName(value);
        setEditing(false);
      } catch { setFailed(true); }
    }}>
      <input name="alias" autoFocus maxLength={32} defaultValue={name} placeholder="本机备注" aria-label={`账号 ${shortId} 的本机备注`} />
      <button type="submit" aria-label="保存备注"><Check size={16} /></button>
      <button type="button" aria-label="取消" onClick={() => setEditing(false)}><X size={16} /></button>
      {failed && <small role="alert">无法保存本机备注</small>}
    </form>
  );
}

function QuotaAccountCard({ account }: { account: CliStatsQuotaAccount }) {
  const { agent } = account;
  const sampled = Date.parse(agent.observedAt);
  const ready = agent.status === "ready" || agent.status === "ok";
  const fresh = ready && isFreshQuotaSample(sampled, Date.now());
  const status = ready && !fresh ? "stale" : agent.status;
  const stamp = formatQuotaTime(sampled);
  const sources = account.sources.map(s => s.deviceName || s.installationId.slice(0, 8));
  const showProvider = agent.harnessId === "antigravity" || new Set(agent.windows.map(w => w.provider)).size > 1;
  return (
    <article className="na-quota-card" data-fresh={fresh}>
      <div className="na-quota-head">
        {agent.accountId ? <QuotaAccountName accountId={agent.accountId} /> : <strong>待识别账号</strong>}
        <div className="na-quota-status">
          <span>{QUOTA_STATUS_LABELS[status] ?? status}</span>
          {agent.plan && <span>{agent.plan}</span>}
        </div>
      </div>
      {agent.windows.map((win) => {
        const used = Math.max(0, Math.min(100, win.usedPercent));
        const remaining = 100 - used;
        const percent = remaining > 0 && remaining < 0.01 ? "<0.01" : remaining.toLocaleString(undefined, { maximumFractionDigits: 2 });
        const remainingText = `剩余 ${percent}%`;
        const provider = showProvider && win.provider && win.provider !== "Google" ? ` · ${win.provider}` : "";
        const label = quotaWindowLabel(win.label, win.windowMinutes) + provider;
        const tone = !fresh ? "idle" : used === 100 ? "exhaust" : used >= 80 ? "tight" : "ok";
        const resetText = formatQuotaTime(win.resetsAt);
        return (
          <div key={`${win.provider ?? ""}:${win.label}:${win.windowMinutes}`} className="na-quota-window" data-pace={tone}>
            <div className="na-quota-window-head" aria-hidden="true">
              <span>{label}</span>
              <span className="na-quota-remaining">剩余 <strong>{percent}%</strong></span>
            </div>
            <div className="na-quota-track" role="meter" aria-label={label} aria-valuetext={remainingText}
              aria-valuemin={0} aria-valuemax={100} aria-valuenow={remaining} title={`${label} · ${remainingText}`}>
              <span style={{ width: `${remaining}%` }} />
            </div>
            <div className="na-quota-meta">
              <span>
                {fresh && (used === 100 ? "已用尽" : win.cyclePace && CYCLE_PACE_LABELS[win.cyclePace])}
              </span>
              <span>
                {resetText && `${resetText} 重置`}
              </span>
            </div>
          </div>
        );
      })}
      {(stamp || sources.length > 0) && (
        <div className="na-quota-sample">
          {stamp && <span>采样于 {stamp}</span>}
          {sources.length > 0 && <span>来源 {sources.join("、")}</span>}
        </div>
      )}
    </article>
  );
}

function QuotasTab({ data, loading }: { data: CliStatsQuotasResponse | null; loading: boolean }) {
  if (!data) {
    return (
      <div className="na-stats-empty" role="status">
        <strong>{loading ? "正在加载配额…" : "暂无配额数据"}</strong>
      </div>
    );
  }
  const groups = quotaHarnessAccounts(data.devices);
  if (!groups.length) {
    return (
      <div className="na-stats-empty">
        <strong>暂无账号额度</strong>
      </div>
    );
  }

  return (
    <div className="na-quota-harnesses">
      {groups.map(({ harnessId, accounts, latestUnread }) => (
        <section key={harnessId} className="na-stats-card">
          <div className="na-stats-card-head na-quota-harness-head">
            <HarnessMark agentId={harnessId} size="sm" />
            <h3>{QUOTA_HARNESS_NAMES[harnessId] ?? harnessId}</h3>
          </div>
          {accounts.length > 0 ? (
            <div className="na-quota-accounts">
              {accounts.map(account => <QuotaAccountCard key={account.id} account={account} />)}
            </div>
          ) : (
            <span className="na-quota-meta">{QUOTA_STATUS_LABELS[latestUnread?.status ?? "unavailable"] ?? "未读取到配额"}</span>
          )}
        </section>
      ))}
    </div>
  );
}

function SkillsTab({ data, loading }: { data: CliStatsSkillsResponse | null; loading: boolean }) {
  if (!data) {
    return (
      <div className="na-stats-empty" role="status">
        <strong>{loading ? "正在加载 Skill 统计…" : "暂无 Skill 统计"}</strong>
      </div>
    );
  }
  if (!data.items.length) {
    return (
      <div className="na-stats-empty">
        <strong>暂无 Skill 调用记录</strong>
      </div>
    );
  }

  const maxCount = Math.max(1, ...data.items.map((item) => item.useCount));

  return (
    <section className="na-stats-card">
      <div className="na-stats-card-head">
        <h3>Skill 使用排行</h3>
        <span className="na-stats-badge">{data.items.length} 项</span>
      </div>
      <div className="na-skill-list">
        {data.items.map((item, idx) => {
          const widthPct = (item.useCount / maxCount) * 100;
          const sr = formatRatePercent(item.successRate);
          const dur =
            item.avgDurationMs.value !== null && Number.isFinite(item.avgDurationMs.value)
              ? formatDurationMs(item.avgDurationMs.value)
              : "";
          const delta = item.previousDeltaPct;
          return (
            <div key={item.skillKey || `${item.name}-${idx}`} className="na-skill-row">
              <div className="na-skill-title-cell">
                <span className="na-skill-rank">{String(idx + 1).padStart(2, "0")}</span>
                <div className="na-skill-name-col">
                  <span className="na-skill-name" title={item.skillKey}>
                    {item.name}
                  </span>
                  {item.activeDays ? <small className="na-skill-days">使用 {item.activeDays} 天</small> : null}
                </div>
              </div>
              <div className="na-skill-bar">
                <span style={{ width: `${widthPct}%` }} />
              </div>
              <strong className="na-skill-count">{item.useCount.toLocaleString()} 次</strong>
              <span className="na-skill-meta">
                {typeof delta === "number" && Number.isFinite(delta) && delta !== 0 ? (
                  <em className={`na-delta-chip ${delta > 0 ? "is-up" : "is-down"}`}>
                    {delta > 0 ? <ArrowUpRight size={11} /> : <ArrowDownRight size={11} />}
                    {Math.abs(delta).toFixed(0)}%
                  </em>
                ) : null}
                {sr !== "--" && <span>成功率 {sr}</span>}
                {dur && <span>平均 {dur}</span>}
              </span>
            </div>
          );
        })}
      </div>
    </section>
  );
}
