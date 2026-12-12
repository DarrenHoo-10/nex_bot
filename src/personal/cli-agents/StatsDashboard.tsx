import { useCallback, useEffect, useId, useMemo, useRef, useState, type KeyboardEvent } from "react";
import {
  Activity,
  ArrowDownRight,
  ArrowLeft,
  ArrowUpRight,
  CalendarDays,
  ChevronLeft,
  ChevronRight,
  Clock,
  Code2,
  Cpu,
  Database,
  DollarSign,
  FileCode2,
  Flame,
  Gauge,
  Layers,
  SlidersHorizontal,
  RefreshCw,
  ShieldCheck,
  Sparkles,
  Trophy,
  Wrench,
  X,
  Zap,
} from "lucide-react";
import type { CliDeviceView } from "../../../shared/cli-agents";
import { isFreshQuotaSample, quotaHarnessAccounts } from "../../../shared/cli-stats";
import type {
  CliStatsBreakdownItem,
  CliStatsDeviceOption,
  CliStatsEstimatedCost,
  CliStatsHourlyDistribution,
  CliStatsMetric,
  CliStatsModelsResponse,
  CliStatsOverviewResponse,
  CliStatsQuotaAccount,
  CliStatsQuotasResponse,
  CliStatsSkillsResponse,
} from "../../../shared/cli-stats";
import {
  cliErrorText,
  fetchStatsModels,
  fetchStatsOverview,
  fetchStatsQuotas,
  fetchStatsSkills,
  type CliStatsQuery,
} from "./api";
import { HarnessMark } from "./tokendance/HarnessMark";
import { AGENT_LABEL } from "./session-model";
import { TokenActivityCalendar } from "./TokenActivityCalendar";
import {
  AgentDonutCard,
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

function shanghaiTodayString(): string {
  try {
    return new Intl.DateTimeFormat("en-CA", { timeZone: "Asia/Shanghai" }).format(new Date());
  } catch {
    return new Date().toISOString().slice(0, 10);
  }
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
  if (v === undefined || v === null || !Number.isFinite(v) || v <= 0) return "--";
  return v >= 100 ? v.toFixed(0) : v.toFixed(1);
}

function primaryTpsValue(metric?: CliStatsMetric<number>): number | null {
  if (!metric) return null;
  const v = metric.p50 ?? metric.value;
  return typeof v === "number" && Number.isFinite(v) && v > 0 ? v : null;
}

function formatTps(metric?: CliStatsMetric<number>): string {
  return formatTpsNumber(primaryTpsValue(metric));
}

function hasTpsDistribution(metric?: CliStatsMetric<number>): boolean {
  if (!metric) return false;
  return (
    (typeof metric.p50 === "number" && Number.isFinite(metric.p50) && metric.p50 > 0) ||
    (typeof metric.p99 === "number" && Number.isFinite(metric.p99) && metric.p99 > 0)
  );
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

function formatCost(costs?: readonly CliStatsEstimatedCost[]): string {
  if (!costs?.length) return "--";
  const parts = costs
    .map((c) => {
      const amount = Number(c.amount);
      if (!Number.isFinite(amount)) return null;
      const sym = c.currency === "USD" ? "$" : c.currency === "CNY" ? "¥" : `${c.currency} `;
      return `${sym}${amount >= 100 ? amount.toFixed(0) : amount.toFixed(2)}`;
    })
    .filter((item): item is string => item !== null);
  return parts.length ? parts.join(" + ") : "--";
}

function formatQuotaTime(ts?: number | null): string {
  if (ts === undefined || ts === null || !Number.isFinite(ts) || ts <= 0) return "";
  const ms = ts > 1e12 ? ts : ts * 1000;
  const date = new Date(ms);
  const now = new Date();
  const hh = String(date.getHours()).padStart(2, "0");
  const mm = String(date.getMinutes()).padStart(2, "0");
  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate();
  if (sameDay) return `${hh}:${mm}`;
  return `${date.getMonth() + 1}/${date.getDate()} ${hh}:${mm}`;
}

function formatWatermarkDate(iso?: string | null): string {
  if (!iso) return "";
  const match = iso.match(/(\d{4})-(\d{2})-(\d{2})/);
  return match ? `${match[2]}.${match[3]}` : "";
}

const QUOTA_STATUS_LABELS: Record<string, string> = {
  ready: "正常", ok: "正常", stale: "历史读数", expired: "快照已过期",
  unavailable: "未读取到配额", network_error: "读取失败", auth_required: "需要登录", no_quota: "无配额", unlimited: "不限额度",
};
const QUOTA_HARNESS_NAMES: Record<string, string> = {
  antigravity: AGENT_LABEL.agy, "claude-code": AGENT_LABEL.claude, codex: AGENT_LABEL.codex, zcode: AGENT_LABEL.zcode,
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
  const shanghaiToday = useMemo(shanghaiTodayString, []);
  const [tab, setTab] = useState<StatsTab>("overview");
  const [range, setRange] = useState<StatsRange>("30d");
  const [selectedDate, setSelectedDate] = useState<string | null>(() => (isYmd(focusDate) ? focusDate : null));
  const [deviceFilter, setDeviceFilter] = useState("");
  const [agentFilter, setAgentFilter] = useState("");
  const [modelFilter, setModelFilter] = useState("");
  const [filtersOpen, setFiltersOpen] = useState(false);
  const [trendView, setTrendView] = useState<ModelsTrendView>("by_model");
  const [refreshTick, setRefreshTick] = useState(0);

  const scrollToTop = useCallback(() => {
    scrollRef.current?.scrollTo({ top: 0 });
    const hostScroll = rootRef.current?.closest(".preferences-content");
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

  const [overview, setOverview] = useState<CliStatsOverviewResponse | null>(null);
  const [models, setModels] = useState<CliStatsModelsResponse | null>(null);
  const [quotas, setQuotas] = useState<CliStatsQuotasResponse | null>(null);
  const [skills, setSkills] = useState<CliStatsSkillsResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");

  const deviceOptions = useMemo<CliStatsDeviceOption[]>(() => {
    if (overview?.devices?.length) return overview.devices;
    return (coreDevices ?? []).map((d) => ({
      installationId: d.id,
      deviceId: d.id,
      deviceName: d.name,
      osType: "",
      online: d.online,
    }));
  }, [overview?.devices, coreDevices]);

  const availableAgents = overview?.availableAgents ?? [];
  const availableModels = overview?.availableModels ?? [];
  const usesModel = tab === "overview" || tab === "models";
  const showDevice = deviceOptions.length > 0 || Boolean(deviceFilter);
  const showAgent = availableAgents.length > 0 || Boolean(agentFilter);
  const showModel = usesModel && (availableModels.length > 0 || Boolean(modelFilter));
  const filterCount = Number(Boolean(deviceFilter)) + Number(Boolean(agentFilter)) + Number(usesModel && Boolean(modelFilter));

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
  }), [selectedDate, range, deviceId, installationId, agentFilter, modelFilter]);

  const modelsTrendMode: "by_model" | "by_harness" = trendView === "by_harness" ? "by_harness" : "by_model";

  const refresh = useCallback(() => {
    setRefreshTick((tick) => tick + 1);
  }, []);

  useEffect(() => {
    if (!active || tab !== "quotas") return;
    const refreshVisible = () => { if (!document.hidden) refresh(); };
    const timer = window.setInterval(refreshVisible, 60_000);
    document.addEventListener("visibilitychange", refreshVisible);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", refreshVisible);
    };
  }, [active, tab, refresh]);

  const resetFilters = () => {
    setDeviceFilter("");
    setAgentFilter("");
    if (usesModel) setModelFilter("");
  };

  const selectTab = (next: StatsTab) => {
    setTab(next);
    setFiltersOpen(false);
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

  useEffect(() => {
    if (!active) return;
    const controller = new AbortController();
    setLoading(true);
    setError("");

    const run = async () => {
      try {
        if (tab === "overview") {
          const data = await fetchStatsOverview(queryFilter, controller.signal);
          if (!controller.signal.aborted) setOverview(data);
        } else if (tab === "models") {
          const data = await fetchStatsModels({ ...queryFilter, mode: modelsTrendMode }, controller.signal);
          if (!controller.signal.aborted) setModels(data);
        } else if (tab === "quotas") {
          const data = await fetchStatsQuotas(undefined, controller.signal);
          if (!controller.signal.aborted) setQuotas(data);
        } else {
          const data = await fetchStatsSkills(
            {
              range: queryFilter.range,
              from: queryFilter.from,
              to: queryFilter.to,
              deviceId: queryFilter.deviceId,
              installationId: queryFilter.installationId,
              agent: queryFilter.agent,
            },
            controller.signal,
          );
          if (!controller.signal.aborted) setSkills(data);
        }
      } catch (cause) {
        if (controller.signal.aborted) return;
        setError(cliErrorText(cause, "统计数据加载失败"));
      } finally {
        if (!controller.signal.aborted) setLoading(false);
      }
    };

    void run();
    return () => controller.abort();
  }, [active, tab, range, queryFilter, modelsTrendMode, refreshTick]);

  const response = { overview, models, quotas, skills }[tab];
  const activeError = error || response?.error;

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
              {showDevice && <label>
                <span>设备</span>
                <select className="na-stats-device-select" aria-label="按设备筛选" value={deviceFilter} onChange={(event) => setDeviceFilter(event.target.value)}>
                  <option value="">全部设备</option>
                  {deviceFilter && !deviceOptions.some((dev) => (dev.deviceId || dev.installationId) === deviceFilter) && <option value={deviceFilter}>{deviceFilter}</option>}
                  {deviceOptions.map((dev) => <option key={dev.installationId} value={dev.deviceId || dev.installationId}>{deviceLabel(dev)}</option>)}
                </select>
              </label>}
              {showAgent && <label>
                <span>Agent</span>
                <select className="na-stats-device-select" aria-label="按 Agent 筛选" value={agentFilter} onChange={(event) => setAgentFilter(event.target.value)}>
                  <option value="">全部 Agent</option>
                  {agentFilter && !availableAgents.includes(agentFilter) && <option value={agentFilter}>{agentFilter}</option>}
                  {availableAgents.map((agent) => <option key={agent} value={agent}>{agent}</option>)}
                </select>
              </label>}
              {showModel && <label>
                <span>模型</span>
                <select className="na-stats-device-select" aria-label="按模型筛选" value={modelFilter} onChange={(event) => setModelFilter(event.target.value)}>
                  <option value="">全部模型</option>
                  {modelFilter && !availableModels.includes(modelFilter) && <option value={modelFilter}>{modelFilter}</option>}
                  {availableModels.map((model) => <option key={model} value={model}>{model}</option>)}
                </select>
              </label>}
              {filterCount > 0 && <button type="button" className="na-stats-reset" onClick={resetFilters} aria-label="清除筛选"><X size={12}/>重置</button>}
            </div>
          </>}
        </div>}
      </header>

      <div ref={scrollRef} className="na-stats-scroll" id={`${id}-panel`} role="tabpanel" aria-labelledby={`${id}-${tab}`} aria-busy={loading}>
        <div className="na-stats-inner">
          {response?.configured === false ? (
            <div className="na-stats-empty">
              <strong>统计服务未连接</strong>
              <span>Core 尚未配置 TokenDance 统计通道</span>
            </div>
          ) : activeError ? (
            <div className="na-stats-empty" role="alert">
              <strong>{activeError}</strong>
              <button type="button" className="na-tcal-more" onClick={refresh}>
                重试
              </button>
            </div>
          ) : tab === "overview" ? (
            <OverviewTab
              data={overview}
              loading={loading}
              selectedDate={selectedDate}
              selectedAgent={agentFilter}
              selectedModel={modelFilter}
              onSelectDate={selectCalendarDate}
              onSelectAgent={setAgentFilter}
              onSelectModel={setModelFilter}
              onOpenSkills={() => selectTab("skills")}
            />
          ) : tab === "models" ? (
            <ModelsTab
              data={models}
              loading={loading}
              trendView={trendView}
              selectedModel={modelFilter}
              onSelectModel={setModelFilter}
              onTrendViewChange={setTrendView}
            />
          ) : tab === "quotas" ? (
            <QuotasTab data={quotas} loading={loading} />
          ) : (
            <SkillsTab data={skills} loading={loading} />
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
  const inputCtx = summary.inputContextTokens ?? summary.inputTokens;
  const genLines = summary.generatedCodeLines ?? summary.codeAddedLines;
  const rank = data.ranking?.rank ?? null;
  const rankDelta = data.ranking?.delta ?? null;
  const watermark = formatWatermarkDate(data.sync?.watermarkAt ?? data.range?.to);

  return (
    <>
      <div className="na-kpi-grid">
        <article className="na-kpi-card">
          <div className="na-kpi-label">
            <span>总 Tokens</span>
            <Layers size={14} style={{ color: "#6366f1" }} />
          </div>
          <div className="na-kpi-value">{formatTokens(summary.totalTokens)}</div>
          <div className="na-kpi-sub">
            输入上下文 {formatTokens(inputCtx)} · 输出 {formatTokens(summary.outputTokens)}
          </div>
        </article>

        <article className="na-kpi-card">
          <div className="na-kpi-label">
            <span>会话与消息</span>
            <Clock size={14} style={{ color: "#ec4899" }} />
          </div>
          <div className="na-kpi-value">
            {summary.sessionCount > 0 ? summary.sessionCount.toLocaleString() : (summary.messageCount ?? 0).toLocaleString()}
            <span className="na-kpi-unit">{summary.sessionCount > 0 ? "会话" : "消息"}</span>
          </div>
          <div className="na-kpi-sub">
            {summary.messageCount ? `${summary.messageCount.toLocaleString()} 消息` : `${summary.modelRequestCount.toLocaleString()} 请求`}
            {summary.userMessageCount ? ` (${summary.userMessageCount.toLocaleString()} 用户)` : ""}
            {` · ${formatDurationMs(summary.activeTimeMs)}`}
          </div>
        </article>

        <article className="na-kpi-card" data-highlight="tps">
          <div className="na-kpi-label">
            <span className="na-kpi-label-group">
              <span>输出速度<span className="na-kpi-tps-abbr"> (TPS)</span></span>
              {summary.outputTps.p50 !== null && summary.outputTps.p50 !== undefined ? (
                <span className="na-kpi-tps-badge">中位数</span>
              ) : null}
            </span>
            <Zap size={14} style={{ color: "var(--na-chart-tps, #8b5cf6)" }} />
          </div>
          <div className="na-kpi-value">
            {formatTps(summary.outputTps)}
            <span className="na-kpi-unit">tok/s</span>
          </div>
          {hasTpsDistribution(summary.outputTps) ? (
            <div className="na-kpi-tps-dist">
              <span>
                <em>均值</em>
                <b>{formatTpsNumber(summary.outputTps.mean ?? summary.outputTps.value)}</b>
              </span>
              <span data-primary="1">
                <em>中位</em>
                <b>{formatTpsNumber(summary.outputTps.p50 ?? summary.outputTps.value)}</b>
              </span>
              <span>
                <em>P99</em>
                <b>{formatTpsNumber(summary.outputTps.p99)}</b>
              </span>
            </div>
          ) : null}
          <div className="na-kpi-sub">
            {tpsKnown > 0 ? `流式采样 ${tpsKnown.toLocaleString()} 次 · 输出 ${formatTokens(summary.outputTokens)}` : `输出 ${formatTokens(summary.outputTokens)}`}
          </div>
        </article>

        <article className="na-kpi-card" data-highlight="cache">
          <div className="na-kpi-label">
            <span>缓存命中率</span>
            <Database size={14} style={{ color: "var(--na-chart-cache, #0ea5e9)" }} />
          </div>
          <div className="na-kpi-value">{formatRatePercent(summary.cacheHitRate)}</div>
          <div className="na-kpi-bar">
            <span style={{ width: `${cachePct}%` }} />
          </div>
          <div className="na-kpi-sub">
            读 {formatTokens(summary.cacheReadTokens)} · 写 {formatTokens(summary.cacheWriteTokens)}
          </div>
        </article>

        <article className="na-kpi-card">
          <div className="na-kpi-label">
            <span>估算费用</span>
            <DollarSign size={14} style={{ color: "#f59e0b" }} />
          </div>
          <div className="na-kpi-value">{formatCost(summary.estimatedCosts)}</div>
          <div className="na-kpi-sub">
            {savingsText !== "--" ? `缓存省 ${savingsText}` : `推理 ${formatTokens(summary.reasoningTokens)}`}
          </div>
        </article>

        <article className="na-kpi-card">
          <div className="na-kpi-label">
            <span>代码产出</span>
            <Code2 size={14} style={{ color: "#a855f7" }} />
          </div>
          <div className="na-kpi-value">
            +{formatTokens(genLines)}
            <span className="na-kpi-unit">行</span>
          </div>
          <div className="na-kpi-sub">
            -{formatTokens(summary.codeRemovedLines)}
            {summary.codeFileTouchCount > 0 ? ` · ${summary.codeFileTouchCount.toLocaleString()} 文件` : ""}
          </div>
        </article>

        <article className="na-kpi-card">
          <div className="na-kpi-label">
            <span>单行代码 Token</span>
            <FileCode2 size={14} style={{ color: "#f43f5e" }} />
          </div>
          <div className="na-kpi-value">{formatDecimal(summary.tokensPerCodeLine)}</div>
          <div className="na-kpi-sub">
            {genLines > 0 ? `基于 ${formatTokens(genLines)} 行生成代码` : "暂无代码行采样"}
          </div>
        </article>

        <article className="na-kpi-card">
          <div className="na-kpi-label">
            <span>工具与 Skill</span>
            <Wrench size={14} style={{ color: "#0ea5e9" }} />
          </div>
          <div className="na-kpi-value">
            {(summary.toolCallCount + summary.skillUseCount).toLocaleString()}
            <span className="na-kpi-unit">次</span>
          </div>
          <div className="na-kpi-sub">
            {summary.toolCallCount.toLocaleString()} 工具 · {summary.skillUseCount.toLocaleString()} Skill
          </div>
        </article>
      </div>

      <div className="na-context-strip">
        <span>
          <Trophy size={13} />
          社区排名 <b>{rank !== null ? `#${rank}` : "暂未上榜"}</b>
          {rankDelta !== null && rankDelta !== 0 ? (
            <em className={`na-delta-chip ${rankDelta > 0 ? "is-up" : "is-down"}`}>
              {rankDelta > 0 ? <ArrowUpRight size={11} /> : <ArrowDownRight size={11} />}
              {Math.abs(rankDelta)}
            </em>
          ) : null}
        </span>
        <span>
          <Flame size={13} />
          连续活跃 <b>{summary.currentStreakDays} 天</b>
          {summary.longestStreakDays > 0 ? <small>（最长 {summary.longestStreakDays} 天）</small> : null}
        </span>
        <span>
          <ShieldCheck size={13} />
          {data.sync?.lastCommittedAt ? "已同步至 TokenDance" : "等待首次同步"}
        </span>
        {watermark ? <span className="na-context-time">{watermark} · UTC+8</span> : null}
      </div>

      <div className="na-stats-row na-stats-row-wide">
        <TokenTrajectoryCard
          points={data.trendPoints ?? []}
          period={data.period}
          range={data.range}
          summary={summary}
          granularity={data.trendGranularity}
        />
        <AgentDonutCard
          agents={data.agents ?? []}
          selectedAgent={selectedAgent}
          onSelectAgent={onSelectAgent}
        />
      </div>

      <div className="na-stats-row">
        <ModelShareCard
          models={data.models ?? []}
          selectedModel={selectedModel}
          onSelectModel={onSelectModel}
        />
        <HourlyCard distribution={data.hourlyDistribution} />
      </div>

      <div className="na-stats-row na-stats-row-cal">
        <TokenActivityCalendar
          days={data.calendar}
          streakDays={summary.currentStreakDays}
          activeDays={summary.activeDays}
          selectedDate={selectedDate}
          onSelectDate={onSelectDate}
        />
        <div className="na-stats-side-stack">
          <TopSkillsCard skills={data.topSkills ?? []} onViewAll={onOpenSkills} />
          <DeviceSyncCard sync={data.sync} devices={data.devices} />
        </div>
      </div>
    </>
  );
}

function hourSlot(hour: number): "night" | "morning" | "afternoon" | "evening" {
  if (hour < 6) return "night";
  if (hour < 12) return "morning";
  if (hour < 18) return "afternoon";
  return "evening";
}

function HourlyCard({ distribution }: { distribution?: CliStatsHourlyDistribution }) {
  const [hoveredHour, setHoveredHour] = useState<number | null>(null);
  const buckets = useMemo(() => {
    const byHour = new Map((distribution?.buckets ?? []).map((b) => [b.hour, b]));
    return Array.from({ length: 24 }, (_, hour) => {
      const existing = byHour.get(hour);
      return (
        existing ?? {
          hour,
          totalTokens: 0,
          outputTokens: 0,
          requestCount: 0,
          outputTps: { value: null, coverage: "unavailable" as const },
        }
      );
    });
  }, [distribution]);

  const maxTokens = Math.max(1, ...buckets.map((b) => b.totalTokens));
  const totalTokens = buckets.reduce((sum, b) => sum + b.totalTokens, 0);
  const peak = distribution?.peakHour;
  const inspected = hoveredHour !== null ? buckets[hoveredHour] : peak !== null && peak !== undefined ? buckets[peak] : undefined;

  return (
    <section className="na-stats-card na-hourly-card">
      <div className="na-stats-card-head">
        <h3>24 小时分布</h3>
        <span className="na-stats-badge na-hourly-peak-badge">
          {peak !== null && peak !== undefined ? `高峰 ${String(peak).padStart(2, "0")}:00` : "暂无高峰"}
        </span>
      </div>

      <div className="na-hourly-readout" aria-live="polite">
        {inspected && inspected.totalTokens > 0 ? (
          <>
            <span className="na-hourly-readout-time">
              {String(inspected.hour).padStart(2, "0")}:00–{String((inspected.hour + 1) % 24).padStart(2, "0")}:00
            </span>
            <strong>{formatTokens(inspected.totalTokens)} Token</strong>
            {inspected.requestCount > 0 ? <span>· {inspected.requestCount} 次请求</span> : null}
            {formatTps(inspected.outputTps) !== "--" ? <span>· {formatTps(inspected.outputTps)} tok/s</span> : null}
          </>
        ) : (
          <span>共 {formatTokens(totalTokens)} Token · 悬停柱条查看时段明细</span>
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
            {buckets.map((bucket) => {
              const pct = bucket.totalTokens > 0 ? Math.max(5, Math.round((bucket.totalTokens / maxTokens) * 100)) : 0;
              const isPeak = peak === bucket.hour && bucket.totalTokens > 0;
              const isHovered = hoveredHour === bucket.hour;
              const tps = formatTps(bucket.outputTps);
              const tip = `${String(bucket.hour).padStart(2, "0")}:00 · ${formatTokens(bucket.totalTokens)} tokens${tps !== "--" ? ` · ${tps} tok/s` : ""}`;
              return (
                <button
                  key={bucket.hour}
                  type="button"
                  className="na-hour-col"
                  data-slot={hourSlot(bucket.hour)}
                  data-peak={isPeak ? "1" : undefined}
                  data-active={isHovered ? "1" : undefined}
                  aria-label={tip}
                  title={tip}
                  onMouseEnter={() => setHoveredHour(bucket.hour)}
                  onMouseLeave={() => setHoveredHour((cur) => (cur === bucket.hour ? null : cur))}
                  onFocus={() => setHoveredHour(bucket.hour)}
                  onBlur={() => setHoveredHour((cur) => (cur === bucket.hour ? null : cur))}
                >
                  <span
                    className={`na-hour-bar${bucket.totalTokens === 0 ? " is-empty" : ""}`}
                    style={{ height: bucket.totalTokens > 0 ? `${pct}%` : "3px" }}
                  />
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
        <div className="na-hourly-legend" aria-hidden="true">
          <span><i data-slot="night" />深夜</span>
          <span><i data-slot="morning" />上午</span>
          <span><i data-slot="afternoon" />下午</span>
          <span><i data-slot="evening" />晚间</span>
          <span><i data-peak="1" />高峰</span>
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
  data: CliStatsModelsResponse | null;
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

  const maxModelTps = Math.max(
    1,
    ...data.models.map((item) => primaryTpsValue(item.outputTps) ?? 0),
  );

  return (
    <>
      <section className="na-stats-card">
        <div className="na-stats-card-head">
          <h3>趋势分析</h3>
          <div className="na-stats-seg" role="tablist" aria-label="趋势维度">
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
                role="tab"
                aria-selected={trendView === id}
                onClick={() => onTrendViewChange(id)}
              >
                {label}
              </button>
            ))}
          </div>
        </div>
        <InteractiveModelsTrendChart points={data.trendPoints} seriesKeys={data.seriesKeys} view={trendView} />
      </section>

      <ModelShareCard models={data.models} selectedModel={selectedModel} onSelectModel={onSelectModel} />

      <section className="na-stats-card">
        <div className="na-stats-card-head">
          <h3>模型效率明细</h3>
          <span className="na-stats-badge">{data.models.length} 个模型</span>
        </div>
        {data.models.length ? (
          <div className="na-table-wrap">
            <table className="na-stats-table">
              <thead>
                <tr>
                  <th>模型</th>
                  <th className="num">TPS (中位数)</th>
                  <th className="num">均值 / P99</th>
                  <th className="num">缓存命中率</th>
                  <th className="num">总 Tokens</th>
                  <th className="num">占比</th>
                  <th className="num">请求</th>
                  <th className="num">费用</th>
                </tr>
              </thead>
              <tbody>
                {data.models.map((item) => (
                  <ModelRow key={item.key} item={item} maxTps={maxModelTps} />
                ))}
              </tbody>
            </table>
          </div>
        ) : (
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
                  <span
                    title={
                      hasTpsDistribution(agent.outputTps)
                        ? `中位 ${formatTps(agent.outputTps)} · 均值 ${formatTpsNumber(agent.outputTps.mean)} · P99 ${formatTpsNumber(agent.outputTps.p99)} tok/s`
                        : undefined
                    }
                  >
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

function ModelRow({ item, maxTps }: { item: CliStatsBreakdownItem; maxTps: number }) {
  const tpsVal = primaryTpsValue(item.outputTps) ?? 0;
  const tpsWidth = tpsVal > 0 ? Math.max(6, Math.min(100, Math.round((tpsVal / maxTps) * 100))) : 0;
  const cachePct = rateToPercent(item.cacheHitRate);
  return (
    <tr>
      <td>
        <span className="na-model-name" title={item.key}>
          {item.name}
        </span>
      </td>
      <td className="num">
        <span className="na-mini-bar">
          <span>{formatTps(item.outputTps)}</span>
          <span className="na-mini-track">
            <span style={{ width: `${tpsWidth}%`, background: "var(--na-chart-tps, #8b5cf6)" }} />
          </span>
        </span>
      </td>
      <td className="num na-model-tps-dist">{formatTpsDistPair(item.outputTps)}</td>
      <td className="num">
        <span className="na-mini-bar">
          <span>{formatRatePercent(item.cacheHitRate)}</span>
          <span className="na-mini-track">
            <span style={{ width: `${cachePct}%`, background: "var(--na-chart-cache, #0ea5e9)" }} />
          </span>
        </span>
      </td>
      <td className="num">{formatTokens(item.totalTokens)}</td>
      <td className="num">{formatShare(item.share)}</td>
      <td className="num">{item.requestCount.toLocaleString()}</td>
      <td className="num">{formatCost(item.estimatedCosts)}</td>
    </tr>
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
    <article className="na-quota-card">
      <div className="na-harness-card-head">
        <strong>{agent.accountId ? `账号 ${agent.accountId.slice(0, 8).toUpperCase()}` : "待识别账号"}</strong>
        {agent.plan ? <span className="na-stats-badge">{agent.plan}</span> : null}
        <span className="na-stats-badge">{QUOTA_STATUS_LABELS[status] ?? status}</span>
      </div>
      {(stamp || sources.length > 0) && (
        <div className="na-quota-sample">
          {stamp && <span>采样于 {stamp}</span>}
          {sources.length > 0 && <span>来源 {sources.join("、")}</span>}
        </div>
      )}
      {agent.windows.map((win) => {
        const used = Math.max(0, Math.min(100, win.usedPercent));
        const remaining = Math.round((100 - used) * 100) / 100;
        const remainingText = `剩余 ${remaining.toLocaleString()}%`;
        const provider = showProvider && win.provider && win.provider !== "Google" ? ` · ${win.provider}` : "";
        const label = quotaWindowLabel(win.label, win.windowMinutes) + provider;
        const tone = !fresh ? "idle" : used === 100 ? "exhaust" : used >= 80 ? "tight" : "ok";
        const resetText = formatQuotaTime(win.resetsAt);
        return (
          <div key={`${win.provider ?? ""}:${win.label}:${win.windowMinutes}`} className="na-quota-window" data-pace={tone}>
            <div className="na-quota-window-head" aria-hidden="true">
              <span>{label}</span>
              <strong>{remainingText}</strong>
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
          const widthPct = Math.max(4, Math.round((item.useCount / maxCount) * 100));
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
              <span className="na-skill-meta">
                {item.useCount.toLocaleString()} 次
                {typeof delta === "number" && Number.isFinite(delta) && delta !== 0 ? (
                  <em className={`na-delta-chip ${delta > 0 ? "is-up" : "is-down"}`}>
                    {delta > 0 ? <ArrowUpRight size={11} /> : <ArrowDownRight size={11} />}
                    {Math.abs(delta).toFixed(0)}%
                  </em>
                ) : null}
                {sr !== "--" ? ` · ${sr}` : ""}
                {dur ? ` · ${dur}` : ""}
              </span>
            </div>
          );
        })}
      </div>
    </section>
  );
}
