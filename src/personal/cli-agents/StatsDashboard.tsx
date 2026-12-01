import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Activity,
  ArrowDownRight,
  ArrowLeft,
  ArrowUpRight,
  Clock,
  Code2,
  Cpu,
  Database,
  DollarSign,
  FileCode2,
  Flame,
  Gauge,
  Layers,
  ListOrdered,
  RefreshCw,
  ShieldCheck,
  Sparkles,
  Trophy,
  Wrench,
  X,
  Zap,
} from "lucide-react";
import type { CliDeviceView } from "../../../shared/cli-agents";
import type {
  CliStatsActivityItem,
  CliStatsActivityResponse,
  CliStatsBreakdownItem,
  CliStatsDeviceOption,
  CliStatsEstimatedCost,
  CliStatsHourlyDistribution,
  CliStatsMetric,
  CliStatsModelsResponse,
  CliStatsOverviewResponse,
  CliStatsQuotaPace,
  CliStatsQuotasResponse,
  CliStatsSkillsResponse,
} from "../../../shared/cli-stats";
import {
  cliErrorText,
  fetchStatsActivity,
  fetchStatsModels,
  fetchStatsOverview,
  fetchStatsQuotas,
  fetchStatsSkills,
  type CliStatsQuery,
} from "./api";
import { HarnessMark } from "./tokendance/HarnessMark";
import { TokenActivityCalendar } from "./TokenActivityCalendar";
import {
  ActivityLogPanel,
  AgentDonutCard,
  DeviceSyncCard,
  InteractiveModelsTrendChart,
  ModelShareCard,
  TokenTrajectoryCard,
  TopSkillsCard,
  type ModelsTrendView,
} from "./StatsTrajectoryCharts";

type StatsTab = "overview" | "models" | "quotas" | "skills" | "activity";
type StatsRange = "today" | "7d" | "30d" | "90d" | "all";

export interface StatsDashboardProps {
  devices?: readonly CliDeviceView[];
  embedded?: boolean;
  active?: boolean;
  onBack?(): void;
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
  ready: "正常", ok: "正常", stale: "数据较旧", expired: "已过期",
  unavailable: "暂无额度", auth_required: "需要登录", no_quota: "暂无额度", unlimited: "不限额度",
};

function quotaWindowLabel(label: string, minutes: number): string {
  const lower = label.toLowerCase();
  if (lower === "five_hour" || lower === "5h" || minutes === 300) return "5 小时窗口";
  if (lower === "weekly" || lower === "7d" || minutes === 10080) return "每周窗口";
  if (lower === "daily" || lower === "24h" || minutes === 1440) return "每日窗口";
  return label || `${minutes}m`;
}

function quotaPaceLabel(pace: CliStatsQuotaPace): string {
  switch (pace) {
    case "exhaust":
      return "即将耗尽";
    case "tight":
      return "偏紧";
    case "ok":
      return "正常";
    default:
      return "低速";
  }
}

function deviceLabel(dev: CliStatsDeviceOption): string {
  const base = dev.deviceName?.trim() || `${dev.osType} (${dev.installationId.slice(0, 6)})`;
  return dev.online === false ? `${base} · 离线` : base;
}

export function StatsDashboard({ devices: coreDevices, embedded = false, active = true, onBack }: StatsDashboardProps) {
  const [tab, setTab] = useState<StatsTab>("overview");
  const [range, setRange] = useState<StatsRange>("30d");
  const [deviceFilter, setDeviceFilter] = useState("");
  const [agentFilter, setAgentFilter] = useState("");
  const [modelFilter, setModelFilter] = useState("");
  const [trendView, setTrendView] = useState<ModelsTrendView>("by_model");
  const [refreshTick, setRefreshTick] = useState(0);

  const [overview, setOverview] = useState<CliStatsOverviewResponse | null>(null);
  const [models, setModels] = useState<CliStatsModelsResponse | null>(null);
  const [quotas, setQuotas] = useState<CliStatsQuotasResponse | null>(null);
  const [skills, setSkills] = useState<CliStatsSkillsResponse | null>(null);
  const [activity, setActivity] = useState<CliStatsActivityResponse | null>(null);
  const [activityItems, setActivityItems] = useState<CliStatsActivityItem[]>([]);
  const [loadingMoreActivity, setLoadingMoreActivity] = useState(false);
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

  const queryFilter = useMemo<CliStatsQuery>(() => {
    const selected = deviceOptions.find(
      (d) => (d.deviceId && d.deviceId === deviceFilter) || d.installationId === deviceFilter,
    );
    return {
      range,
      ...(selected?.deviceId
        ? { deviceId: selected.deviceId }
        : selected?.installationId
          ? { installationId: selected.installationId }
          : deviceFilter
            ? { installationId: deviceFilter }
            : {}),
      ...(agentFilter ? { agent: agentFilter } : {}),
      ...(modelFilter ? { model: modelFilter } : {}),
      tzOffsetMinutes: -new Date().getTimezoneOffset(),
    };
  }, [range, deviceFilter, agentFilter, modelFilter, deviceOptions]);

  const modelsTrendMode: "by_model" | "by_harness" = trendView === "by_harness" ? "by_harness" : "by_model";

  const refresh = useCallback(() => {
    setRefreshTick((tick) => tick + 1);
  }, []);

  const resetFilters = useCallback(() => {
    setDeviceFilter("");
    setAgentFilter("");
    setModelFilter("");
  }, []);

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
          const data = await fetchStatsQuotas(
            { deviceId: queryFilter.deviceId, installationId: queryFilter.installationId },
            controller.signal,
          );
          if (!controller.signal.aborted) setQuotas(data);
        } else if (tab === "skills") {
          const data = await fetchStatsSkills(
            { range, deviceId: queryFilter.deviceId, installationId: queryFilter.installationId, agent: queryFilter.agent },
            controller.signal,
          );
          if (!controller.signal.aborted) setSkills(data);
        } else {
          const data = await fetchStatsActivity(
            { range, agent: queryFilter.agent, model: queryFilter.model, limit: 50 },
            controller.signal,
          );
          if (!controller.signal.aborted) {
            setActivity(data);
            setActivityItems(data.items);
          }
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

  const loadMoreActivity = useCallback(async () => {
    if (!activity?.nextCursor || loadingMoreActivity) return;
    setLoadingMoreActivity(true);
    try {
      const next = await fetchStatsActivity({
        range,
        agent: queryFilter.agent,
        model: queryFilter.model,
        cursor: activity.nextCursor,
        limit: 50,
      });
      setActivity(next);
      setActivityItems((prev) => [...prev, ...next.items]);
    } catch (cause) {
      setError(cliErrorText(cause, "加载更多活动失败"));
    } finally {
      setLoadingMoreActivity(false);
    }
  }, [activity?.nextCursor, loadingMoreActivity, range, queryFilter.agent, queryFilter.model]);

  const activeConfigured =
    tab === "overview"
      ? overview?.configured
      : tab === "models"
        ? models?.configured
        : tab === "quotas"
          ? quotas?.configured
          : tab === "skills"
            ? skills?.configured
            : activity?.configured;

  const activeError =
    error ||
    (tab === "overview"
      ? overview?.error
      : tab === "models"
        ? models?.error
        : tab === "quotas"
          ? quotas?.error
          : tab === "skills"
            ? skills?.error
            : activity?.error) ||
    "";

  const hasFilters = Boolean(deviceFilter || agentFilter || modelFilter);

  return (
    <section className={`na-stats${embedded ? " is-embedded" : ""}`} aria-label="用量统计">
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
        <div className="na-stats-controls">
          {tab !== "quotas" ? (
            <div className="na-stats-seg" role="tablist" aria-label="时间范围">
              {RANGES.map((item) => (
                <button
                  key={item.id}
                  type="button"
                  role="tab"
                  aria-selected={range === item.id}
                  onClick={() => setRange(item.id)}
                >
                  {item.label}
                </button>
              ))}
            </div>
          ) : null}
          {deviceOptions.length > 0 && tab !== "activity" ? (
            <select
              className="na-stats-device-select"
              aria-label="按设备筛选"
              value={deviceFilter}
              onChange={(event) => setDeviceFilter(event.target.value)}
            >
              <option value="">全部设备</option>
              {deviceOptions.map((dev) => {
                const value = dev.deviceId || dev.installationId;
                return (
                  <option key={dev.installationId} value={value}>
                    {deviceLabel(dev)}
                  </option>
                );
              })}
            </select>
          ) : null}
          {availableAgents.length > 0 && tab !== "quotas" ? (
            <select
              className="na-stats-device-select"
              aria-label="按 Agent 筛选"
              value={agentFilter}
              onChange={(event) => setAgentFilter(event.target.value)}
            >
              <option value="">全部 Agent</option>
              {availableAgents.map((id) => (
                <option key={id} value={id}>
                  {id}
                </option>
              ))}
            </select>
          ) : null}
          {availableModels.length > 0 && (tab === "overview" || tab === "models" || tab === "activity") ? (
            <select
              className="na-stats-device-select"
              aria-label="按模型筛选"
              value={modelFilter}
              onChange={(event) => setModelFilter(event.target.value)}
            >
              <option value="">全部模型</option>
              {availableModels.map((id) => (
                <option key={id} value={id}>
                  {id}
                </option>
              ))}
            </select>
          ) : null}
          {hasFilters ? (
            <button type="button" className="na-stats-reset" onClick={resetFilters} title="清除筛选">
              <X size={12} />
              <span>重置</span>
            </button>
          ) : null}
          <button
            type="button"
            className="icon-button na-stats-refresh"
            aria-label="刷新统计"
            title="刷新"
            disabled={loading}
            onClick={refresh}
          >
            <RefreshCw size={14} className={loading ? "spin" : undefined} />
          </button>
        </div>
      </header>

      <nav className="na-stats-tabs" role="tablist" aria-label="统计分类">
        <button type="button" role="tab" aria-selected={tab === "overview"} onClick={() => setTab("overview")}>
          <Activity size={14} />
          <span>总览</span>
        </button>
        <button type="button" role="tab" aria-selected={tab === "models"} onClick={() => setTab("models")}>
          <Cpu size={14} />
          <span>模型与效率</span>
        </button>
        <button type="button" role="tab" aria-selected={tab === "quotas"} onClick={() => setTab("quotas")}>
          <Gauge size={14} />
          <span>配额监控</span>
        </button>
        <button type="button" role="tab" aria-selected={tab === "skills"} onClick={() => setTab("skills")}>
          <Sparkles size={14} />
          <span>Skill</span>
        </button>
        <button type="button" role="tab" aria-selected={tab === "activity"} onClick={() => setTab("activity")}>
          <ListOrdered size={14} />
          <span>活动明细</span>
        </button>
      </nav>

      <div className="na-stats-scroll">
        <div className="na-stats-inner">
          {activeConfigured === false ? (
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
              selectedAgent={agentFilter}
              selectedModel={modelFilter}
              onSelectAgent={setAgentFilter}
              onSelectModel={setModelFilter}
              onOpenSkills={() => setTab("skills")}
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
          ) : tab === "skills" ? (
            <SkillsTab data={skills} loading={loading} />
          ) : (
            <ActivityLogPanel
              items={activityItems}
              loading={loading}
              supported={activity?.supported !== false}
              hasMore={Boolean(activity?.nextCursor)}
              loadingMore={loadingMoreActivity}
              onLoadMore={loadMoreActivity}
            />
          )}
        </div>
      </div>
    </section>
  );
}

function OverviewTab({
  data,
  loading,
  selectedAgent,
  selectedModel,
  onSelectAgent,
  onSelectModel,
  onOpenSkills,
}: {
  data: CliStatsOverviewResponse | null;
  loading: boolean;
  selectedAgent: string;
  selectedModel: string;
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

      <div className="na-kpi-grid">
        <article className="na-kpi-card" data-highlight="tps">
          <div className="na-kpi-label">
            <span className="na-kpi-label-group">
              <span>输出速度 (TPS)</span>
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

function QuotasTab({ data, loading }: { data: CliStatsQuotasResponse | null; loading: boolean }) {
  if (!data) {
    return (
      <div className="na-stats-empty" role="status">
        <strong>{loading ? "正在加载配额…" : "暂无配额数据"}</strong>
      </div>
    );
  }
  if (!data.devices.length) {
    return (
      <div className="na-stats-empty">
        <strong>暂无配额快照</strong>
        <span>设备上报 Claude Code / Codex / Antigravity 配额后将自动显示</span>
      </div>
    );
  }

  return (
    <div className="na-quota-devices">
      {data.devices.map((group) => (
        <section key={group.installationId} className="na-stats-card">
          <div className="na-stats-card-head">
            <h3>{group.deviceName || `${group.osType} (${group.installationId.slice(0, 6)})`}</h3>
            <span className="na-stats-badge">
              {group.osType}
              {group.online === true ? " · 在线" : group.online === false ? " · 离线" : ""}
            </span>
          </div>
          <div className="na-quota-agents">
            {group.agents.map((agent) => (
              <article key={`${agent.harnessId}:${agent.observedAt}`} className="na-quota-card">
                <div className="na-harness-card-head">
                  <HarnessMark agentId={agent.harnessId} size="sm" />
                  <strong>{agent.harnessId}</strong>
                  {agent.plan ? <span className="na-stats-badge">{agent.plan}</span> : null}
                  <span className="na-stats-badge">{QUOTA_STATUS_LABELS[agent.status] ?? agent.status}</span>
                </div>
                {agent.windows.map((win) => {
                  const pct = Math.max(0, Math.min(100, win.usedPercent));
                  const exhaustText = formatQuotaTime(win.projectedExhaustAt);
                  const resetText = formatQuotaTime(win.resetsAt);
                  return (
                    <div key={`${win.provider ?? ""}:${win.label}:${win.windowMinutes}`} className="na-quota-window" data-pace={win.pace}>
                      <div className="na-quota-window-head">
                        <span>{quotaWindowLabel(win.label, win.windowMinutes)}{agent.harnessId === "antigravity" && win.provider && win.provider !== "Google" ? ` · ${win.provider}` : ""}</span>
                        <strong>{pct.toFixed(0)}%</strong>
                      </div>
                      <div className="na-quota-track">
                        <span style={{ width: `${pct}%` }} />
                      </div>
                      <div className="na-quota-meta">
                        <span>
                          {quotaPaceLabel(win.pace)}
                          {typeof win.burnRatePerHour === "number" && win.burnRatePerHour > 0
                            ? ` · ${win.burnRatePerHour.toFixed(1)}%/h`
                            : ""}
                        </span>
                        <span>
                          {win.pace === "exhaust" && exhaustText
                            ? `预计 ${exhaustText} 耗尽`
                            : resetText
                              ? `${resetText} 重置`
                              : ""}
                        </span>
                      </div>
                    </div>
                  );
                })}
              </article>
            ))}
          </div>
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
