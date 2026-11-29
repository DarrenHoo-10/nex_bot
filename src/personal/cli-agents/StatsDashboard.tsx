import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Activity,
  ArrowLeft,
  Cpu,
  Gauge,
  RefreshCw,
  Sparkles,
  Zap,
  Database,
  Layers,
  Clock,
  DollarSign,
  Code2,
} from "lucide-react";
import type { CliDeviceView } from "../../../shared/cli-agents";
import type {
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
  CliStatsTrendPoint,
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
import { TokenActivityCalendar } from "./TokenActivityCalendar";

type StatsTab = "overview" | "models" | "quotas" | "skills";
type StatsRange = "today" | "7d" | "30d" | "90d";
type TrendView = "by_model" | "by_harness" | "tps" | "cache";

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
];

const SERIES_COLORS = [
  "#6366f1",
  "#0ea5e9",
  "#a855f7",
  "#f43f5e",
  "#f59e0b",
  "#ec4899",
];

function formatTokens(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return "0";
  if (n >= 1e9) return `${(n / 1e9).toFixed(2)}B`;
  if (n >= 1e6) return `${(n / 1e6).toFixed(n >= 1e7 ? 1 : 2)}M`;
  if (n >= 1e3) return `${(n / 1e3).toFixed(n >= 1e4 ? 1 : 1)}K`;
  return Math.round(n).toLocaleString();
}

function formatTps(metric?: CliStatsMetric<number>): string {
  if (!metric || metric.value === null || !Number.isFinite(metric.value)) return "--";
  return metric.value >= 100 ? metric.value.toFixed(0) : metric.value.toFixed(1);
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
  const [trendView, setTrendView] = useState<TrendView>("by_model");
  const [refreshTick, setRefreshTick] = useState(0);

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
      tzOffsetMinutes: -new Date().getTimezoneOffset(),
    };
  }, [range, deviceFilter, deviceOptions]);

  const modelsTrendMode: "by_model" | "by_harness" = trendView === "by_harness" ? "by_harness" : "by_model";

  const refresh = useCallback(() => {
    setRefreshTick((tick) => tick + 1);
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
        } else {
          const data = await fetchStatsSkills(queryFilter, controller.signal);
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
  }, [active, tab, queryFilter, modelsTrendMode, refreshTick]);

  const activeConfigured =
    tab === "overview"
      ? overview?.configured
      : tab === "models"
        ? models?.configured
        : tab === "quotas"
          ? quotas?.configured
          : skills?.configured;

  const activeError =
    error ||
    (tab === "overview"
      ? overview?.error
      : tab === "models"
        ? models?.error
        : tab === "quotas"
          ? quotas?.error
          : skills?.error) ||
    "";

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
          {deviceOptions.length > 0 ? (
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
              <button type="button" className="na-stats-trigger" onClick={refresh}>
                重试
              </button>
            </div>
          ) : tab === "overview" ? (
            <OverviewTab data={overview} loading={loading} />
          ) : tab === "models" ? (
            <ModelsTab data={models} loading={loading} trendView={trendView} onTrendViewChange={setTrendView} />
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

function OverviewTab({ data, loading }: { data: CliStatsOverviewResponse | null; loading: boolean }) {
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

  return (
    <>
      <div className="na-kpi-grid">
        <article className="na-kpi-card" data-highlight="tps">
          <div className="na-kpi-label">
            <span>输出速度 (TPS)</span>
            <Zap size={14} style={{ color: "var(--na-chart-tps, #8b5cf6)" }} />
          </div>
          <div className="na-kpi-value">
            {formatTps(summary.outputTps)}
            <span className="na-kpi-unit">tok/s</span>
          </div>
          <div className="na-kpi-sub">
            {tpsKnown > 0 ? `采样 ${tpsKnown.toLocaleString()} 次 · 输出 ${formatTokens(summary.outputTokens)}` : `输出 ${formatTokens(summary.outputTokens)}`}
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
            <Layers size={14} />
          </div>
          <div className="na-kpi-value">{formatTokens(summary.totalTokens)}</div>
          <div className="na-kpi-sub">
            输入 {formatTokens(summary.inputTokens)} · 输出 {formatTokens(summary.outputTokens)}
          </div>
        </article>

        <article className="na-kpi-card">
          <div className="na-kpi-label">
            <span>会话 / 请求</span>
            <Clock size={14} />
          </div>
          <div className="na-kpi-value">
            {summary.sessionCount.toLocaleString()}
            <span className="na-kpi-unit">会话</span>
          </div>
          <div className="na-kpi-sub">
            {summary.childSessionCount > 0 ? `子会话 ${summary.childSessionCount} · ` : ""}
            {summary.modelRequestCount.toLocaleString()} 请求 · {formatDurationMs(summary.activeTimeMs)}
          </div>
        </article>

        <article className="na-kpi-card">
          <div className="na-kpi-label">
            <span>估算费用</span>
            <DollarSign size={14} />
          </div>
          <div className="na-kpi-value">{formatCost(summary.estimatedCosts)}</div>
          <div className="na-kpi-sub">
            {savingsText !== "--" ? `缓存省 ${savingsText}` : `推理 ${formatTokens(summary.reasoningTokens)}`}
          </div>
        </article>

        <article className="na-kpi-card">
          <div className="na-kpi-label">
            <span>代码与工具</span>
            <Code2 size={14} />
          </div>
          <div className="na-kpi-value">
            +{formatTokens(summary.codeAddedLines)}
            <span className="na-kpi-unit">行</span>
          </div>
          <div className="na-kpi-sub">
            -{formatTokens(summary.codeRemovedLines)} · {summary.toolCallCount.toLocaleString()} 工具 · {summary.skillUseCount.toLocaleString()} Skill
          </div>
        </article>
      </div>

      <div className="na-stats-row">
        <TokenActivityCalendar
          days={data.calendar}
          streakDays={summary.currentStreakDays}
          activeDays={summary.activeDays}
        />
        <HourlyCard distribution={data.hourlyDistribution} />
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
  onTrendViewChange,
}: {
  data: CliStatsModelsResponse | null;
  loading: boolean;
  trendView: TrendView;
  onTrendViewChange(view: TrendView): void;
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
    ...data.models.map((item) => (item.outputTps.value !== null && Number.isFinite(item.outputTps.value) ? item.outputTps.value : 0)),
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
        <TrendChart points={data.trendPoints} seriesKeys={data.seriesKeys} view={trendView} />
      </section>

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
                  <th className="num">TPS</th>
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
                  <span>TPS {formatTps(agent.outputTps)}</span>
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
  const tpsVal = item.outputTps.value ?? 0;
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

function TrendChart({
  points,
  seriesKeys,
  view,
}: {
  points: readonly CliStatsTrendPoint[];
  seriesKeys: readonly string[];
  view: TrendView;
}) {
  if (!points.length) {
    return <div className="na-kpi-sub">暂无趋势数据</div>;
  }

  const width = 760;
  const height = 184;
  const padLeft = 44;
  const padRight = 14;
  const padTop = 14;
  const padBottom = 26;
  const plotW = width - padLeft - padRight;
  const plotH = height - padTop - padBottom;

  if (view === "tps" || view === "cache") {
    const values = points.map((pt) => {
      if (view === "tps") return pt.outputTps.value;
      if (pt.cacheHitRate.value === null) return null;
      return pt.cacheHitRate.value <= 1 ? pt.cacheHitRate.value * 100 : pt.cacheHitRate.value;
    });
    const defined = values.filter((v): v is number => v !== null && Number.isFinite(v));
    if (!defined.length) {
      return <div className="na-kpi-sub">{view === "tps" ? "暂无 TPS 采样数据" : "暂无缓存命中采样数据"}</div>;
    }
    const maxVal = view === "cache" ? 100 : Math.max(10, Math.ceil(Math.max(...defined) * 1.15));
    const strokeColor = view === "tps" ? "var(--na-chart-tps, #8b5cf6)" : "var(--na-chart-cache, #0ea5e9)";
    const coords = points
      .map((pt, i) => {
        const val = values[i];
        if (val === null || !Number.isFinite(val)) return null;
        const x = padLeft + (points.length === 1 ? plotW / 2 : (i / (points.length - 1)) * plotW);
        const y = padTop + plotH - (Math.max(0, val) / maxVal) * plotH;
        return { x, y, val, bucket: pt.bucket };
      })
      .filter((c): c is { x: number; y: number; val: number; bucket: string } => c !== null);

    const linePath = coords.map((c, idx) => `${idx === 0 ? "M" : "L"}${c.x.toFixed(1)},${c.y.toFixed(1)}`).join(" ");
    const areaPath =
      coords.length > 1
        ? `${linePath} L${coords[coords.length - 1]!.x.toFixed(1)},${(padTop + plotH).toFixed(1)} L${coords[0]!.x.toFixed(1)},${(padTop + plotH).toFixed(1)} Z`
        : "";
    const gradId = view === "tps" ? "na-tps-grad" : "na-cache-grad";

    return (
      <svg className="na-trend-chart" viewBox={`0 0 ${width} ${height}`} role="img" aria-label={view === "tps" ? "TPS 趋势" : "缓存命中率趋势"}>
        <defs>
          <linearGradient id={gradId} x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stopColor={strokeColor} stopOpacity="0.28" />
            <stop offset="100%" stopColor={strokeColor} stopOpacity="0" />
          </linearGradient>
        </defs>
        {[0, 0.5, 1].map((ratio) => {
          const y = padTop + plotH * (1 - ratio);
          const label = view === "cache" ? `${Math.round(maxVal * ratio)}%` : `${Math.round(maxVal * ratio)}`;
          return (
            <g key={ratio}>
              <line x1={padLeft} y1={y} x2={width - padRight} y2={y} stroke="var(--na-line)" strokeDasharray="3 3" />
              <text x={padLeft - 6} y={y + 4} textAnchor="end" fontSize="10" fill="var(--na-muted)">
                {label}
              </text>
            </g>
          );
        })}
        {areaPath ? <path d={areaPath} fill={`url(#${gradId})`} /> : null}
        <path d={linePath} fill="none" stroke={strokeColor} strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" />
        {coords.map((c) => (
          <circle key={c.bucket} cx={c.x} cy={c.y} r="3.2" fill={strokeColor}>
            <title>
              {c.bucket} · {view === "cache" ? `${c.val.toFixed(1)}%` : `${c.val.toFixed(1)} tok/s`}
            </title>
          </circle>
        ))}
        {axisTickIndices(points.length).map((idx) => {
          const x = padLeft + (points.length === 1 ? plotW / 2 : (idx / (points.length - 1)) * plotW);
          return (
            <text key={idx} x={x} y={height - 6} textAnchor="middle" fontSize="10" fill="var(--na-muted)">
              {shortBucket(points[idx]!.bucket)}
            </text>
          );
        })}
      </svg>
    );
  }

  const keys = seriesKeys.length ? seriesKeys.slice(0, SERIES_COLORS.length) : ["total"];
  const maxTotal = Math.max(1, ...points.map((pt) => pt.totalTokens));
  const step = plotW / Math.max(1, points.length);
  const barW = Math.max(4, Math.min(26, step * 0.68));

  return (
    <>
      <svg className="na-trend-chart" viewBox={`0 0 ${width} ${height}`} role="img" aria-label="Token 趋势">
        {[0, 0.5, 1].map((ratio) => {
          const y = padTop + plotH * (1 - ratio);
          return (
            <g key={ratio}>
              <line x1={padLeft} y1={y} x2={width - padRight} y2={y} stroke="var(--na-line)" strokeDasharray="3 3" />
              <text x={padLeft - 6} y={y + 4} textAnchor="end" fontSize="10" fill="var(--na-muted)">
                {formatTokens(maxTotal * ratio)}
              </text>
            </g>
          );
        })}
        {points.map((pt, idx) => {
          const x = padLeft + idx * step + (step - barW) / 2;
          let acc = 0;
          if (!seriesKeys.length || !pt.series) {
            const h = (pt.totalTokens / maxTotal) * plotH;
            const y = padTop + plotH - h;
            return (
              <rect
                key={pt.bucket}
                x={x}
                y={y}
                width={barW}
                height={Math.max(1, h)}
                rx={2.5}
                fill={SERIES_COLORS[0]}
              >
                <title>{`${pt.bucket} · ${formatTokens(pt.totalTokens)} tokens`}</title>
              </rect>
            );
          }
          return (
            <g key={pt.bucket}>
              {keys.map((key, kIdx) => {
                const val = pt.series?.[key] ?? 0;
                if (val <= 0) return null;
                const h = (val / maxTotal) * plotH;
                acc += h;
                const y = padTop + plotH - acc;
                return (
                  <rect
                    key={key}
                    x={x}
                    y={y}
                    width={barW}
                    height={Math.max(1, h)}
                    rx={kIdx === keys.length - 1 ? 2.5 : 0}
                    fill={SERIES_COLORS[kIdx % SERIES_COLORS.length]}
                  >
                    <title>{`${pt.bucket} · ${key}: ${formatTokens(val)}`}</title>
                  </rect>
                );
              })}
            </g>
          );
        })}
        {axisTickIndices(points.length).map((idx) => {
          const x = padLeft + idx * step + step / 2;
          return (
            <text key={idx} x={x} y={height - 6} textAnchor="middle" fontSize="10" fill="var(--na-muted)">
              {shortBucket(points[idx]!.bucket)}
            </text>
          );
        })}
      </svg>
      {seriesKeys.length > 0 ? (
        <div className="na-trend-legend">
          {keys.map((key, idx) => (
            <span key={key} className="na-trend-legend-item">
              <i className="na-trend-legend-dot" style={{ background: SERIES_COLORS[idx % SERIES_COLORS.length] }} />
              <span>{key === "other" ? "其他" : key}</span>
            </span>
          ))}
        </div>
      ) : null}
    </>
  );
}

function axisTickIndices(count: number): number[] {
  if (count <= 0) return [];
  if (count <= 6) return Array.from({ length: count }, (_, i) => i);
  const steps = 5;
  const out = new Set<number>();
  for (let i = 0; i <= steps; i++) {
    out.add(Math.round((i * (count - 1)) / steps));
  }
  return [...out];
}

function shortBucket(bucket: string): string {
  if (/^\d{4}-\d{2}-\d{2}$/.test(bucket)) return bucket.slice(5);
  return bucket.slice(-5);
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
                  <span className="na-stats-badge">{agent.status === "ok" ? "正常" : agent.status}</span>
                </div>
                {agent.windows.map((win) => {
                  const pct = Math.max(0, Math.min(100, win.usedPercent));
                  const exhaustText = formatQuotaTime(win.projectedExhaustAt);
                  const resetText = formatQuotaTime(win.resetsAt);
                  return (
                    <div key={`${win.provider ?? ""}:${win.label}:${win.windowMinutes}`} className="na-quota-window" data-pace={win.pace}>
                      <div className="na-quota-window-head">
                        <span>{quotaWindowLabel(win.label, win.windowMinutes)}</span>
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
        {data.items.map((item) => {
          const widthPct = Math.max(4, Math.round((item.useCount / maxCount) * 100));
          const sr = formatRatePercent(item.successRate);
          const dur =
            item.avgDurationMs.value !== null && Number.isFinite(item.avgDurationMs.value)
              ? formatDurationMs(item.avgDurationMs.value)
              : "";
          return (
            <div key={item.skillKey} className="na-skill-row">
              <span className="na-skill-name" title={item.skillKey}>
                {item.name}
              </span>
              <div className="na-skill-bar">
                <span style={{ width: `${widthPct}%` }} />
              </div>
              <span className="na-skill-meta">
                {item.useCount.toLocaleString()} 次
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
