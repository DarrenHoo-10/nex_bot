// TokenDance-inspired multi-hue interactive charts for NexAgent Statistics.
// Spectrum: Sky (#0ea5e9) -> Indigo (#6366f1) -> Violet (#8b5cf6) -> Fuchsia (#d946ef) -> Rose (#f43f5e) -> Amber (#f59e0b).
// Zero monochrome green across all data visuals.

import { useEffect, useId, useMemo, useRef, useState, type PointerEvent } from "react";
import { ArrowDownRight, ArrowUpRight, CheckCircle2, ChevronRight, Flame, Monitor, RefreshCw, Sparkles } from "lucide-react";
import type {
  CliStatsActivityItem,
  CliStatsBreakdownItem,
  CliStatsDeviceOption,
  CliStatsRange,
  CliStatsSkillItem,
  CliStatsSummary,
  CliStatsSyncInfo,
  CliStatsTrendPoint,
} from "../../../shared/cli-stats";
import { HarnessMark } from "./tokendance/HarnessMark";

const HOUR_MS = 3_600_000;
const DAY_MS = 24 * HOUR_MS;
const BEIJING_OFFSET_MS = 8 * HOUR_MS;

export const MULTI_HUE_SERIES = [
  "#6366f1", // Indigo
  "#0ea5e9", // Sky
  "#a855f7", // Violet
  "#f43f5e", // Coral Rose
  "#f59e0b", // Amber
  "#ec4899", // Pink
  "#3b82f6", // Cobalt
  "#f97316", // Tangerine
] as const;

const HARNESS_COLORS: Record<string, string> = {
  claude: "#f97316",
  "claude-code": "#f97316",
  codex: "#6366f1",
  agy: "#a855f7",
  antigravity: "#a855f7",
  cursor: "#0ea5e9",
  zcode: "#ec4899",
  gemini: "#3b82f6",
  windsurf: "#d946ef",
  copilot: "#8b5cf6",
};

const STRUCTURE_SEGMENTS = [
  { key: "cacheRead", label: "缓存读取", color: "#0ea5e9" },
  { key: "cacheWrite", label: "缓存写入", color: "#6366f1" },
  { key: "freshInput", label: "新输入", color: "#a855f7" },
  { key: "output", label: "输出", color: "#f43f5e" },
  { key: "reasoning", label: "推理", color: "#f59e0b" },
] as const;

type StructureKey = (typeof STRUCTURE_SEGMENTS)[number]["key"];

function compactTokens(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return "0";
  if (n >= 1e9) return `${(n / 1e9).toFixed(2)}B`;
  if (n >= 1e6) return `${(n / 1e6).toFixed(n >= 1e7 ? 1 : 2)}M`;
  if (n >= 1e3) return `${(n / 1e3).toFixed(1)}K`;
  return Math.round(n).toLocaleString();
}

function parseBucketTime(bucket: string): number {
  const normalized = bucket.replace(" ", "T");
  if (/^\d{4}-\d{2}$/.test(normalized)) return Date.parse(`${normalized}-01T00:00:00+08:00`);
  if (/^\d{4}-\d{2}-\d{2}$/.test(normalized)) return Date.parse(`${normalized}T00:00:00+08:00`);
  return Date.parse(/[zZ]$|[+-]\d{2}:?\d{2}$/.test(normalized) ? normalized : `${normalized}+08:00`);
}

function harnessColor(key: string, index: number): string {
  const lower = key.trim().toLowerCase();
  return HARNESS_COLORS[lower] ?? MULTI_HUE_SERIES[index % MULTI_HUE_SERIES.length]!;
}

function splitPointStructure(pt: {
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens?: number;
  reasoningTokens?: number;
}): Record<StructureKey, number> {
  const cacheRead = Math.max(0, pt.cacheReadTokens || 0);
  const cacheWrite = Math.max(0, pt.cacheWriteTokens || 0);
  const rawInput = Math.max(0, pt.inputTokens || 0);
  // TokenDance `input_context_tokens` equals prompt + cache read; avoid double-counting cacheRead.
  const freshInput = rawInput >= cacheRead ? rawInput - cacheRead : rawInput;
  const output = Math.max(0, pt.outputTokens || 0);
  const reasoning = Math.max(0, pt.reasoningTokens || 0);
  return { cacheRead, cacheWrite, freshInput, output, reasoning };
}

interface AxisPoint extends CliStatsTrendPoint {
  time: number;
}

interface AxisTick {
  time: number;
  label: string;
}

function buildTrendAxis(
  rawPoints: readonly CliStatsTrendPoint[],
  tickCount: number,
  period: string,
  range?: CliStatsRange,
): { points: AxisPoint[]; ticks: AxisTick[]; start: number; span: number; hourly: boolean; monthly: boolean } {
  let points: AxisPoint[] = rawPoints
    .map((pt) => ({ ...pt, time: parseBucketTime(pt.bucket) }))
    .filter((pt) => Number.isFinite(pt.time))
    .sort((a, b) => a.time - b.time);

  if (range && (period === "today" || period === "7d" || period === "30d")) {
    const from = Date.parse(range.from);
    const to = Date.parse(range.to);
    const unit = period === "today" ? HOUR_MS : DAY_MS;
    if (Number.isFinite(from) && Number.isFinite(to)) {
      const startBucket = Math.floor((from + BEIJING_OFFSET_MS) / unit) * unit - BEIJING_OFFSET_MS;
      const endBucket = Math.floor((to + BEIJING_OFFSET_MS) / unit) * unit - BEIJING_OFFSET_MS;
      const count = Math.round((endBucket - startBucket) / unit) + 1;
      if (count > 0 && count <= 31) {
        const byTime = new Map(points.map((pt) => [pt.time, pt]));
        points = Array.from({ length: count }, (_, idx) => {
          const time = startBucket + idx * unit;
          const hit = byTime.get(time);
          if (hit) return hit;
          const bucket = new Date(time + BEIJING_OFFSET_MS)
            .toISOString()
            .slice(0, period === "today" ? 16 : 10)
            .replace("T", " ");
          return {
            bucket,
            time,
            totalTokens: 0,
            inputTokens: 0,
            outputTokens: 0,
            cacheReadTokens: 0,
            cacheWriteTokens: 0,
            reasoningTokens: 0,
            cacheHitRate: { value: null, coverage: "unavailable" },
            outputTps: { value: null, coverage: "unavailable" },
          };
        });
      }
    }
  }

  if (!points.length) {
    return { points: [], ticks: [], start: 0, span: 0, hourly: false, monthly: false };
  }

  const start = points[0]!.time;
  const end = points[points.length - 1]!.time;
  const span = end - start;
  const hourly = points.some((pt) => /[ T]\d{2}:/.test(pt.bucket));
  const monthly = points.every((pt) => /^\d{4}-\d{2}$/.test(pt.bucket));
  const unit = hourly ? HOUR_MS : DAY_MS;
  const step = Math.max(1, Math.ceil(span / Math.max(1, tickCount - 1) / unit)) * unit;

  const times: number[] = [start];
  if (monthly) {
    const first = new Date(start + BEIJING_OFFSET_MS);
    const last = new Date(end + BEIJING_OFFSET_MS);
    const firstMonth = first.getUTCFullYear() * 12 + first.getUTCMonth();
    const lastMonth = last.getUTCFullYear() * 12 + last.getUTCMonth();
    const mStep = Math.max(1, Math.ceil((lastMonth - firstMonth) / Math.max(1, tickCount - 1)));
    for (let m = firstMonth + mStep; m < lastMonth; m += mStep) {
      times.push(Date.UTC(Math.floor(m / 12), m % 12, 1) - BEIJING_OFFSET_MS);
    }
    if (end > start) times.push(end);
  } else {
    for (let t = Math.ceil((start + BEIJING_OFFSET_MS) / step) * step - BEIJING_OFFSET_MS; t < end; t += step) {
      if (t - start >= step * 0.6 && end - t >= step * 0.6) times.push(t);
    }
    if (end > start) times.push(end);
  }

  const datePart = (t: number) => new Date(t + BEIJING_OFFSET_MS).toISOString().slice(0, 10);
  const ticks: AxisTick[] = times.map((time, idx) => {
    const d = datePart(time);
    const clock = new Date(time + BEIJING_OFFSET_MS).toISOString().slice(11, 16);
    const md = d.slice(5).replace("-", ".");
    const showDate = idx === 0 || d !== datePart(times[idx - 1]!);
    const label = monthly ? d.slice(0, 7) : hourly ? `${showDate ? `${md} ` : ""}${clock}` : md;
    return { time, label };
  });

  return { points, ticks, start, span, hourly, monthly };
}

function smoothSplinePath(coords: readonly { x: number; y: number }[]): string {
  if (!coords.length) return "";
  return coords
    .map((pt, idx) => {
      if (idx === 0) return `M ${pt.x.toFixed(1)} ${pt.y.toFixed(1)}`;
      const prev = coords[idx - 1]!;
      const mid = (prev.x + pt.x) / 2;
      return `C ${mid.toFixed(1)} ${prev.y.toFixed(1)} ${mid.toFixed(1)} ${pt.y.toFixed(1)} ${pt.x.toFixed(1)} ${pt.y.toFixed(1)}`;
    })
    .join(" ");
}

function pointTooltipTime(bucket: string, time: number): string {
  if (/[ T]\d{2}:/.test(bucket)) {
    const iso = new Date(time + BEIJING_OFFSET_MS).toISOString();
    return `${iso.slice(5, 10).replace("-", ".")} ${iso.slice(11, 16)}`;
  }
  if (/^\d{4}-\d{2}$/.test(bucket)) return bucket;
  return bucket.length >= 10 ? bucket.slice(5, 10).replace("-", ".") : bucket;
}

// ---------------------------------------------------------------------------
// 1 & 2. Token Trajectory Smooth Area Chart + Structure Composition
// ---------------------------------------------------------------------------

export interface TokenTrajectoryCardProps {
  points: readonly CliStatsTrendPoint[];
  period: string;
  range?: CliStatsRange;
  summary?: CliStatsSummary;
  granularity?: string;
}

export function TokenTrajectoryCard({ points, period, range, summary, granularity }: TokenTrajectoryCardProps) {
  const uid = useId().replace(/:/g, "");
  const [chartMode, setChartMode] = useState<"total" | "structure">("total");
  const [hoveredIdx, setHoveredIdx] = useState<number | null>(null);
  const wrapRef = useRef<HTMLDivElement>(null);
  const [svgWidth, setSvgWidth] = useState(640);

  useEffect(() => {
    const el = wrapRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(([entry]) => {
      if (entry) setSvgWidth(Math.max(280, Math.round(entry.contentRect.width)));
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [points.length]);

  const tickCount = Math.max(3, Math.min(7, Math.floor(svgWidth / 96)));
  const axis = useMemo(() => buildTrendAxis(points, tickCount, period, range), [points, tickCount, period, range]);

  const seriesTotal = useMemo(
    () => axis.points.reduce((acc, pt) => acc + pt.totalTokens, 0),
    [axis.points],
  );
  const headlineTotal = summary?.totalTokens ?? seriesTotal;

  const structureTotals = useMemo(() => {
    if (summary) {
      return splitPointStructure({
        inputTokens: summary.inputContextTokens ?? summary.inputTokens,
        outputTokens: summary.outputTokens,
        cacheReadTokens: summary.cacheReadTokens,
        cacheWriteTokens: summary.cacheWriteTokens,
        reasoningTokens: summary.reasoningTokens,
      });
    }
    const acc: Record<StructureKey, number> = { cacheRead: 0, cacheWrite: 0, freshInput: 0, output: 0, reasoning: 0 };
    for (const pt of axis.points) {
      const s = splitPointStructure(pt);
      acc.cacheRead += s.cacheRead;
      acc.cacheWrite += s.cacheWrite;
      acc.freshInput += s.freshInput;
      acc.output += s.output;
      acc.reasoning += s.reasoning;
    }
    return acc;
  }, [summary, axis.points]);

  const structureSum =
    structureTotals.cacheRead +
    structureTotals.cacheWrite +
    structureTotals.freshInput +
    structureTotals.output +
    structureTotals.reasoning;

  const height = 212;
  const padTop = 38;
  const padBottom = 28;
  const padX = 12;
  const bottom = height - padBottom;
  const plotH = bottom - padTop;

  const timeX = (t: number) => (axis.span === 0 ? svgWidth / 2 : padX + ((t - axis.start) / axis.span) * (svgWidth - padX * 2));
  const maxVal = Math.max(1, ...axis.points.map((pt) => pt.totalTokens)) * 1.08;
  const valY = (v: number) => bottom - (Math.max(0, v) / maxVal) * plotH;

  const coords = axis.points.map((pt) => ({ x: timeX(pt.time), y: valY(pt.totalTokens) }));
  const linePath = smoothSplinePath(coords);
  const areaPath =
    coords.length > 0
      ? `${linePath} L ${coords[coords.length - 1]!.x.toFixed(1)} ${bottom} L ${coords[0]!.x.toFixed(1)} ${bottom} Z`
      : "";

  const activeIdx =
    hoveredIdx !== null && axis.points.length > 0 ? Math.max(0, Math.min(hoveredIdx, axis.points.length - 1)) : -1;
  const activePoint = activeIdx >= 0 ? axis.points[activeIdx] : null;
  const activeCoord = activeIdx >= 0 ? coords[activeIdx] : null;
  const activeStruct = activePoint ? splitPointStructure(activePoint) : null;

  const handlePointer = (e: PointerEvent<SVGSVGElement>) => {
    if (!axis.points.length) return;
    const rect = e.currentTarget.getBoundingClientRect();
    if (!rect.width) return;
    const pos = ((e.clientX - rect.left) / rect.width) * svgWidth;
    let best = 0;
    let bestDist = Infinity;
    for (let i = 0; i < coords.length; i += 1) {
      const dist = Math.abs(coords[i]!.x - pos);
      if (dist < bestDist) {
        bestDist = dist;
        best = i;
      }
    }
    setHoveredIdx(best);
  };

  const granLabel =
    granularity === "hour" || axis.hourly ? "按小时" : granularity === "month" || axis.monthly ? "按月" : "按天";

  const barStep = axis.points.length > 1 ? (svgWidth - padX * 2) / axis.points.length : 28;
  const barW = Math.max(4, Math.min(22, barStep * 0.66));

  return (
    <section className="na-stats-card na-traj-card">
      <div className="na-stats-card-head">
        <div className="na-traj-title-block">
          <h3>Token 创作轨迹</h3>
          <div className="na-traj-hero-row">
            <strong>{compactTokens(headlineTotal)}</strong>
            <span>Token</span>
            <em className="na-stats-badge">{granLabel}</em>
          </div>
        </div>
        <div className="na-stats-seg" role="tablist" aria-label="轨迹视图">
          <button type="button" role="tab" aria-selected={chartMode === "total"} onClick={() => setChartMode("total")}>
            总用量曲线
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={chartMode === "structure"}
            onClick={() => setChartMode("structure")}
          >
            结构堆叠
          </button>
        </div>
      </div>

      <div className="na-traj-canvas" ref={wrapRef}>
        {axis.points.length === 0 ? (
          <div className="na-traj-empty">当前周期暂无轨迹数据</div>
        ) : (
          <svg
            className="na-traj-svg"
            viewBox={`0 0 ${svgWidth} ${height}`}
            style={{ height }}
            role="img"
            aria-label={`Token 创作轨迹，共 ${compactTokens(headlineTotal)} Token`}
            onPointerMove={handlePointer}
            onPointerDown={handlePointer}
            onPointerLeave={() => setHoveredIdx(null)}
            onPointerCancel={() => setHoveredIdx(null)}
          >
            <defs>
              <linearGradient id={`na-traj-fill-${uid}`} x1="0" y1="0" x2="0" y2="1">
                <stop offset="0%" stopColor="#6366f1" stopOpacity="0.46" />
                <stop offset="55%" stopColor="#a855f7" stopOpacity="0.18" />
                <stop offset="100%" stopColor="#0ea5e9" stopOpacity="0.02" />
              </linearGradient>
              <linearGradient id={`na-traj-stroke-${uid}`} x1="0" y1="0" x2="1" y2="0">
                <stop offset="0%" stopColor="#0ea5e9" />
                <stop offset="48%" stopColor="#6366f1" />
                <stop offset="100%" stopColor="#d946ef" />
              </linearGradient>
            </defs>

            {axis.ticks.map((tick) => {
              const x = timeX(tick.time);
              return (
                <line
                  key={tick.time}
                  x1={x}
                  x2={x}
                  y1={24}
                  y2={bottom}
                  stroke="var(--na-line)"
                  strokeDasharray="3 5"
                  opacity={0.75}
                />
              );
            })}
            <line x1={padX} x2={svgWidth - padX} y1={bottom} y2={bottom} stroke="var(--na-line)" />

            {chartMode === "total" ? (
              <>
                <path d={areaPath} fill={`url(#na-traj-fill-${uid})`} />
                <path d={linePath} fill="none" stroke={`url(#na-traj-stroke-${uid})`} strokeWidth="2.4" strokeLinecap="round" />
              </>
            ) : (
              axis.points.map((pt, idx) => {
                const cx = coords[idx]!.x;
                const segs = splitPointStructure(pt);
                const sum = segs.cacheRead + segs.cacheWrite + segs.freshInput + segs.output + segs.reasoning;
                const scale = sum > 0 ? Math.min(1, pt.totalTokens / Math.max(1, sum)) : 1;
                let yCursor = bottom;
                const isActive = idx === activeIdx;
                return (
                  <g key={pt.bucket} opacity={hoveredIdx !== null && !isActive ? 0.55 : 1}>
                    {STRUCTURE_SEGMENTS.map((seg) => {
                      const rawV = segs[seg.key] * scale;
                      if (rawV <= 0) return null;
                      const h = Math.max(1.5, (rawV / maxVal) * plotH);
                      yCursor -= h;
                      return (
                        <rect
                          key={seg.key}
                          x={cx - barW / 2}
                          y={Math.max(padTop, yCursor)}
                          width={barW}
                          height={h}
                          rx={1.5}
                          fill={seg.color}
                        />
                      );
                    })}
                  </g>
                );
              })
            )}

            {activePoint && activeCoord ? (
              <>
                <line
                  x1={activeCoord.x}
                  x2={activeCoord.x}
                  y1={activeCoord.y}
                  y2={bottom}
                  stroke="#6366f1"
                  strokeDasharray="3 4"
                  opacity={0.75}
                />
                <circle
                  cx={activeCoord.x}
                  cy={activeCoord.y}
                  r="4.8"
                  fill="#4f46e5"
                  stroke="var(--na-paper, #ffffff)"
                  strokeWidth="2.6"
                />
                <g
                  transform={`translate(${Math.max(54, Math.min(svgWidth - 54, activeCoord.x))},${Math.max(2, activeCoord.y - 52)})`}
                  aria-hidden="true"
                >
                  <rect x="-48" width="96" height="42" rx="9" fill="#181c30" opacity="0.95" />
                  <text y="17" textAnchor="middle" fill="#a5b4fc" fontSize="12.5" fontWeight="700">
                    {compactTokens(activePoint.totalTokens)}
                  </text>
                  <text y="33" textAnchor="middle" fill="#e2e8f0" fontSize="10">
                    {pointTooltipTime(activePoint.bucket, activePoint.time)}
                  </text>
                </g>
              </>
            ) : null}

            {axis.ticks.map((tick, idx) => (
              <text
                key={tick.time}
                x={timeX(tick.time)}
                y={height - 6}
                textAnchor={axis.ticks.length === 1 ? "middle" : idx === 0 ? "start" : idx === axis.ticks.length - 1 ? "end" : "middle"}
                fill="var(--na-muted)"
                fontSize="10.5"
              >
                {tick.label}
              </text>
            ))}
          </svg>
        )}
      </div>

      {chartMode === "structure" && activePoint && activeStruct ? (
        <div className="na-traj-struct-readout">
          <span className="na-traj-struct-time">{pointTooltipTime(activePoint.bucket, activePoint.time)}</span>
          {STRUCTURE_SEGMENTS.map((seg) =>
            activeStruct[seg.key] > 0 ? (
              <span key={seg.key} className="na-traj-struct-pill">
                <i style={{ background: seg.color }} />
                {seg.label} <strong>{compactTokens(activeStruct[seg.key])}</strong>
              </span>
            ) : null,
          )}
        </div>
      ) : null}

      {structureSum > 0 ? (
        <div className="na-struct-block">
          <div className="na-struct-bar" role="img" aria-label="Token 构成比例">
            {STRUCTURE_SEGMENTS.map((seg) => {
              const val = structureTotals[seg.key];
              if (val <= 0) return null;
              return (
                <i
                  key={seg.key}
                  style={{ flexGrow: val, background: seg.color }}
                  title={`${seg.label}: ${compactTokens(val)} (${((val / structureSum) * 100).toFixed(1)}%)`}
                />
              );
            })}
          </div>
          <div className="na-struct-legend">
            {STRUCTURE_SEGMENTS.map((seg) => {
              const val = structureTotals[seg.key];
              if (val <= 0) return null;
              const pct = ((val / structureSum) * 100).toFixed(1);
              return (
                <span key={seg.key} className="na-struct-item">
                  <i style={{ background: seg.color }} />
                  <span>{seg.label}</span>
                  <strong>{compactTokens(val)}</strong>
                  <em>{pct}%</em>
                </span>
              );
            })}
          </div>
        </div>
      ) : null}

      <div className="na-traj-footer">
        <span className="na-traj-dot-legend">
          <i /> 已同步 Token
        </span>
        {summary && (summary.currentStreakDays > 0 || summary.longestStreakDays > 0) ? (
          <span className="na-traj-streak">
            <Flame size={13} />
            连续活跃 {summary.currentStreakDays} 天
            {summary.longestStreakDays > summary.currentStreakDays ? ` · 最长 ${summary.longestStreakDays} 天` : ""}
          </span>
        ) : null}
      </div>
    </section>
  );
}

// ---------------------------------------------------------------------------
// 3. Agent Donut Chart
// ---------------------------------------------------------------------------

export interface AgentDonutCardProps {
  agents: readonly CliStatsBreakdownItem[];
  selectedAgent: string;
  onSelectAgent(agentKey: string): void;
}

export function AgentDonutCard({ agents, selectedAgent, onSelectAgent }: AgentDonutCardProps) {
  const normalized = useMemo(() => {
    const total = agents.reduce((acc, item) => acc + item.totalTokens, 0);
    return agents
      .filter((item) => item.totalTokens > 0)
      .map((item, idx) => {
        const pct = item.share > 0 ? (item.share <= 1 ? item.share * 100 : item.share) : total > 0 ? (item.totalTokens / total) * 100 : 0;
        return {
          ...item,
          pct,
          color: harnessColor(item.key, idx),
        };
      });
  }, [agents]);

  const totalTokens = normalized.reduce((acc, item) => acc + item.totalTokens, 0);
  const totalPct = normalized.reduce((acc, item) => acc + item.pct, 0) || 1;
  const stops = useMemo(() => {
    let cursor = 0;
    return normalized
      .map((item, idx) => {
        const start = cursor;
        cursor += (item.pct / totalPct) * 100;
        const gap = normalized.length > 1 && idx < normalized.length - 1 ? 0.8 : 0;
        const end = Math.max(start, cursor - gap);
        return gap
          ? `${item.color} ${start.toFixed(2)}% ${end.toFixed(2)}%, transparent ${end.toFixed(2)}% ${cursor.toFixed(2)}%`
          : `${item.color} ${start.toFixed(2)}% ${cursor.toFixed(2)}%`;
      })
      .join(", ");
  }, [normalized, totalPct]);

  return (
    <section className="na-stats-card na-donut-card">
      <div className="na-stats-card-head">
        <h3>Agent 构成</h3>
        <span className="na-stats-badge">{normalized.length} 个来源</span>
      </div>

      {normalized.length === 0 ? (
        <div className="na-traj-empty">暂无 Agent 用量数据</div>
      ) : (
        <>
          <div className="na-donut-body">
            <div
              className="na-donut-ring"
              style={{ background: `conic-gradient(${stops})` }}
              role="img"
              aria-label={normalized.map((a) => `${a.name} ${a.pct.toFixed(0)}%`).join(", ")}
            >
              <div className="na-donut-hole">
                <span>总 Tokens</span>
                <strong>{compactTokens(totalTokens)}</strong>
              </div>
            </div>
            <div className="na-donut-legend">
              {normalized.slice(0, 5).map((item) => (
                <button
                  key={item.key}
                  type="button"
                  className={`na-donut-legend-row${selectedAgent === item.key ? " is-selected" : ""}`}
                  onClick={() => onSelectAgent(selectedAgent === item.key ? "" : item.key)}
                >
                  <i style={{ background: item.color }} />
                  <HarnessMark agentId={item.key} label={item.name} size="sm" />
                  <span className="na-donut-name">{item.name}</span>
                  <strong>{item.pct.toFixed(0)}%</strong>
                </button>
              ))}
            </div>
          </div>

          <div className="na-donut-rows">
            {normalized.slice(0, 6).map((item) => (
              <button
                key={item.key}
                type="button"
                className={`na-donut-detail-row${selectedAgent === item.key ? " is-selected" : ""}`}
                onClick={() => onSelectAgent(selectedAgent === item.key ? "" : item.key)}
              >
                <span className="na-donut-detail-name">
                  <i style={{ background: item.color }} />
                  {item.name}
                </span>
                <span className="na-donut-detail-meta">
                  <strong>{compactTokens(item.totalTokens)}</strong>
                  <small>Token</small>
                </span>
              </button>
            ))}
          </div>
        </>
      )}
    </section>
  );
}

// ---------------------------------------------------------------------------
// 4. Model Share Stacked Bar + Deduplicated Ranking
// ---------------------------------------------------------------------------

function foldModelKey(modelId: string): string {
  const lowered = modelId.trim().toLowerCase();
  const idx = lowered.indexOf("/models/");
  const slug = idx >= 0 ? lowered.slice(idx + "/models/".length) : lowered;
  let decoded = "";
  for (let i = 0; i < slug.length; i += 1) {
    const ch = slug[i]!;
    const isVersionDot = ch === "p" && i > 0 && i + 1 < slug.length && /\d/.test(slug[i - 1]!) && /\d/.test(slug[i + 1]!);
    decoded += isVersionDot ? "." : ch;
  }
  return decoded;
}

export interface ModelShareCardProps {
  models: readonly CliStatsBreakdownItem[];
  selectedModel: string;
  onSelectModel(modelKey: string): void;
}

export function ModelShareCard({ models, selectedModel, onSelectModel }: ModelShareCardProps) {
  const { rows, distinctCount } = useMemo(() => {
    const merged = new Map<
      string,
      { key: string; rawKey: string; label: string; tokens: number; pct: number; top: number; aliases: string[] }
    >();
    for (const item of models) {
      if (item.totalTokens <= 0) continue;
      const folded = foldModelKey(item.key);
      const isPath = item.key.toLowerCase().includes("/models/");
      const label = isPath ? folded : item.name || item.key;
      const pct = item.share <= 1 ? item.share * 100 : item.share;
      const existing = merged.get(folded);
      if (existing) {
        existing.tokens += item.totalTokens;
        existing.pct += Math.max(0, pct);
        existing.aliases.push(item.key);
        if (item.totalTokens > existing.top) {
          existing.top = item.totalTokens;
          existing.label = label;
          existing.rawKey = item.key;
        }
      } else {
        merged.set(folded, {
          key: folded,
          rawKey: item.key,
          label,
          tokens: item.totalTokens,
          pct: Math.max(0, pct),
          top: item.totalTokens,
          aliases: [item.key],
        });
      }
    }
    const sorted = [...merged.values()].sort((a, b) => b.tokens - a.tokens);
    const MAX_ROWS = 7;
    const head = sorted.slice(0, sorted.length > MAX_ROWS ? MAX_ROWS - 1 : MAX_ROWS);
    const out: Array<{
      key: string;
      rawKey: string;
      label: string;
      tokens: number;
      pct: number;
      top: number;
      aliases: string[];
      color: string;
      isOther: boolean;
    }> = head.map((item, idx) => ({
      ...item,
      color: MULTI_HUE_SERIES[idx % MULTI_HUE_SERIES.length]!,
      isOther: false,
    }));
    const rest = sorted.slice(head.length);
    if (rest.length) {
      out.push({
        key: "__other__",
        rawKey: "",
        label: `其他 (${rest.length})`,
        tokens: rest.reduce((s, r) => s + r.tokens, 0),
        pct: rest.reduce((s, r) => s + r.pct, 0),
        top: 0,
        aliases: [],
        color: "#94a3b8",
        isOther: true,
      });
    }
    return { rows: out, distinctCount: sorted.length };
  }, [models]);

  return (
    <section className="na-stats-card na-mshare-card">
      <div className="na-stats-card-head">
        <h3>模型占比</h3>
        <span className="na-stats-badge">{distinctCount} 个模型</span>
      </div>

      {rows.length === 0 ? (
        <div className="na-traj-empty">当前周期暂无模型记录</div>
      ) : (
        <>
          <div className="na-mshare-bar" role="img" aria-label={rows.map((r) => `${r.label} ${r.pct.toFixed(1)}%`).join(", ")}>
            {rows.map((row) => (
              <i key={row.key} style={{ flexGrow: row.tokens, background: row.color }} title={`${row.label} · ${row.pct.toFixed(1)}%`} />
            ))}
          </div>
          <ul className="na-mshare-list">
            {rows.map((row) => {
              const active = Boolean(selectedModel) && (row.rawKey === selectedModel || row.aliases.includes(selectedModel));
              const pctLabel = row.pct > 0 && row.pct < 0.1 ? "<0.1%" : `${row.pct.toFixed(1)}%`;
              return (
                <li key={row.key}>
                  <button
                    type="button"
                    className={`na-mshare-row${active ? " is-selected" : ""}`}
                    disabled={row.isOther}
                    onClick={() => {
                      if (!row.isOther) onSelectModel(active ? "" : row.rawKey);
                    }}
                  >
                    <i style={{ background: row.color }} />
                    <span className="na-mshare-name" title={row.label}>
                      {row.label}
                    </span>
                    <b className="na-mshare-pct">{pctLabel}</b>
                    <em className="na-mshare-tok">
                      {compactTokens(row.tokens)}
                      <small>Token</small>
                    </em>
                  </button>
                </li>
              );
            })}
          </ul>
        </>
      )}
    </section>
  );
}

// ---------------------------------------------------------------------------
// 6. Device & Sync Status Card
// ---------------------------------------------------------------------------

function relativeTimeLabel(iso?: string | null): string {
  if (!iso) return "—";
  const ts = Date.parse(iso);
  if (!Number.isFinite(ts)) return "—";
  const mins = Math.floor((Date.now() - ts) / 60_000);
  if (mins < 1) return "刚刚";
  if (mins < 60) return `${mins} 分钟前`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return `${hrs} 小时前`;
  return `${Math.floor(hrs / 24)} 天前`;
}

export function DeviceSyncCard({
  sync,
  devices,
}: {
  sync?: CliStatsSyncInfo;
  devices: readonly CliStatsDeviceOption[];
}) {
  const status = sync?.status ?? (sync?.lastCommittedAt ? "healthy" : "unknown");
  const onlineCount = devices.filter((d) => d.online === true).length;

  return (
    <section className="na-stats-card na-sync-card">
      <div className="na-stats-card-head">
        <h3>
          <RefreshCw size={14} className="na-inline-icon" /> 设备与同步
        </h3>
        <span className={`na-sync-pill is-${status}`}>
          <CheckCircle2 size={12} />
          {status === "healthy" ? "同步正常" : status === "warning" ? "同步告警" : "等待同步"}
        </span>
      </div>

      <div className="na-sync-facts">
        <div>
          <span>最近提交</span>
          <strong>{relativeTimeLabel(sync?.lastCommittedAt)}</strong>
        </div>
        <div>
          <span>待同步记录</span>
          <strong>{sync?.pendingLocalCount ?? "—"}</strong>
        </div>
        <div>
          <span>已连接设备</span>
          <strong>
            {devices.length}
            {onlineCount > 0 ? <small> · {onlineCount} 在线</small> : null}
          </strong>
        </div>
      </div>

      {devices.length > 0 ? (
        <div className="na-sync-devices">
          {devices.slice(0, 5).map((dev) => {
            const ownerLabel =
              dev.collectorOwner === "nexbot"
                ? "NexBot 内置采集"
                : dev.collectorOwner === "tokendance"
                  ? "TokenDance 桌面端"
                  : null;
            const meta = [dev.osType, dev.architecture, dev.collectorVersion ? `v${dev.collectorVersion}` : null, ownerLabel]
              .filter(Boolean)
              .join(" · ");
            const healthy = dev.online !== false && dev.installationStatus !== "disabled" && dev.installationStatus !== "revoked";
            return (
              <div key={dev.installationId} className="na-sync-device">
                <Monitor size={15} className="na-sync-dev-icon" />
                <div className="na-sync-dev-info">
                  <strong>{dev.deviceName?.trim() || `${dev.osType} (${dev.installationId.slice(0, 6)})`}</strong>
                  <span>{meta || "采集设备"}</span>
                </div>
                <span className="na-sync-dev-time">{relativeTimeLabel(dev.lastSeenAt)}</span>
                <i className={`na-sync-dot${healthy ? " is-ok" : " is-warn"}`} />
              </div>
            );
          })}
        </div>
      ) : null}
    </section>
  );
}

// ---------------------------------------------------------------------------
// 7a. Compact Top Skills Card (Overview)
// ---------------------------------------------------------------------------

export function TopSkillsCard({
  skills,
  onViewAll,
}: {
  skills: readonly CliStatsSkillItem[];
  onViewAll(): void;
}) {
  return (
    <section className="na-stats-card na-top-skills-card">
      <div className="na-stats-card-head">
        <h3>
          <Sparkles size={14} className="na-inline-icon" /> Skill 排行
        </h3>
        <button type="button" className="na-tcal-more" onClick={onViewAll}>
          <span>全部</span>
          <ChevronRight size={13} />
        </button>
      </div>
      {skills.length === 0 ? (
        <div className="na-kpi-sub">本周期暂无 Skill 调用记录</div>
      ) : (
        <div className="na-top-skills-list">
          {skills.slice(0, 4).map((item, idx) => (
            <div key={item.skillKey || `${item.name}-${idx}`} className="na-top-skill-row">
              <span className="na-skill-rank">{String(idx + 1).padStart(2, "0")}</span>
              <div className="na-top-skill-info">
                <strong title={item.name}>{item.name}</strong>
                <span>
                  {item.activeDays ? `使用 ${item.activeDays} 天` : "近期活跃"}
                  {typeof item.previousDeltaPct === "number" && Number.isFinite(item.previousDeltaPct) && item.previousDeltaPct !== 0 ? (
                    <em className={`na-delta-chip ${item.previousDeltaPct > 0 ? "is-up" : "is-down"}`}>
                      {item.previousDeltaPct > 0 ? <ArrowUpRight size={11} /> : <ArrowDownRight size={11} />}
                      {Math.abs(item.previousDeltaPct).toFixed(0)}%
                    </em>
                  ) : null}
                </span>
              </div>
              <span className="na-top-skill-count">
                <strong>{item.useCount.toLocaleString()}</strong>
                <small>次</small>
              </span>
            </div>
          ))}
        </div>
      )}
    </section>
  );
}

// ---------------------------------------------------------------------------
// 7b. Interactive Smooth Trend Chart for Models & Efficiency Tab
// ---------------------------------------------------------------------------

export type ModelsTrendView = "by_model" | "by_harness" | "tps" | "cache";

function shortBucketLabel(bucket: string): string {
  if (bucket.length >= 16 && /[ T]\d{2}:/.test(bucket)) return bucket.slice(5, 16).replace("-", ".");
  if (bucket.length >= 10) return bucket.slice(5, 10).replace("-", ".");
  return bucket;
}

export function InteractiveModelsTrendChart({
  points,
  seriesKeys,
  view,
}: {
  points: readonly CliStatsTrendPoint[];
  seriesKeys: readonly string[];
  view: ModelsTrendView;
}) {
  const uid = useId().replace(/:/g, "");
  const [hoveredIdx, setHoveredIdx] = useState<number | null>(null);

  if (!points.length) {
    return <div className="na-kpi-sub">暂无趋势数据</div>;
  }

  const width = 760;
  const height = 198;
  const padLeft = 46;
  const padRight = 16;
  const padTop = 36;
  const padBottom = 26;
  const plotW = width - padLeft - padRight;
  const plotH = height - padTop - padBottom;
  const bottom = padTop + plotH;

  const axisTickIndices = (count: number): number[] => {
    if (count <= 1) return [0];
    if (count <= 5) return Array.from({ length: count }, (_, i) => i);
    const step = Math.max(1, Math.floor((count - 1) / 4));
    const out: number[] = [];
    for (let i = 0; i < count; i += step) out.push(i);
    if (out[out.length - 1] !== count - 1) out.push(count - 1);
    return out;
  };

  if (view === "tps" || view === "cache") {
    const values = points.map((pt) => {
      if (view === "tps") return pt.outputTps.p50 ?? pt.outputTps.value;
      if (pt.cacheHitRate.value === null) return null;
      return pt.cacheHitRate.value <= 1 ? pt.cacheHitRate.value * 100 : pt.cacheHitRate.value;
    });
    const defined = values.filter((v): v is number => v !== null && Number.isFinite(v));
    if (!defined.length) {
      return <div className="na-kpi-sub">{view === "tps" ? "暂无 TPS 采样数据" : "暂无缓存命中采样数据"}</div>;
    }
    const p99Values = view === "tps"
      ? points.map((pt) =>
        typeof pt.outputTps.p99 === "number" && Number.isFinite(pt.outputTps.p99) && pt.outputTps.p99 > 0
          ? pt.outputTps.p99
          : null,
      )
      : points.map(() => null);
    const p99Defined = p99Values.filter((v): v is number => v !== null);
    const maxVal = view === "cache"
      ? 100
      : Math.max(10, Math.ceil(Math.max(...defined, ...p99Defined) * 1.15));
    const strokeColor = view === "tps" ? "var(--na-chart-tps, #8b5cf6)" : "var(--na-chart-cache, #0ea5e9)";
    const coords = points
      .map((pt, i) => {
        const val = values[i];
        if (val === null || !Number.isFinite(val)) return null;
        const x = padLeft + (points.length === 1 ? plotW / 2 : (i / (points.length - 1)) * plotW);
        const y = bottom - (Math.max(0, val) / maxVal) * plotH;
        const p99 = p99Values[i];
        const p99Y = p99 !== null ? bottom - (Math.max(0, p99) / maxVal) * plotH : null;
        const mean = view === "tps" && typeof pt.outputTps.mean === "number" && Number.isFinite(pt.outputTps.mean) && pt.outputTps.mean > 0
          ? pt.outputTps.mean
          : null;
        return { x, y, val, p99, p99Y, mean, bucket: pt.bucket };
      })
      .filter((c): c is { x: number; y: number; val: number; p99: number | null; p99Y: number | null; mean: number | null; bucket: string } => c !== null);

    const p99Pairs = view === "tps"
      ? coords.filter((c): c is typeof c & { p99: number; p99Y: number } => c.p99 !== null && c.p99Y !== null)
      : [];
    const linePath = smoothSplinePath(coords);
    const areaPath =
      coords.length > 1
        ? `${linePath} L ${coords[coords.length - 1]!.x.toFixed(1)} ${bottom} L ${coords[0]!.x.toFixed(1)} ${bottom} Z`
        : "";
    const p99LinePath = p99Pairs.length > 1
      ? smoothSplinePath(p99Pairs.map((c) => ({ x: c.x, y: c.p99Y })))
      : "";
    const p99BandPath = p99Pairs.length > 1
      ? `${p99LinePath} L ${[...p99Pairs].reverse().map((c) => `${c.x.toFixed(1)} ${c.y.toFixed(1)}`).join(" L ")} Z`
      : "";
    const activeIdx = hoveredIdx !== null && coords.length > 0 ? Math.max(0, Math.min(hoveredIdx, coords.length - 1)) : -1;
    const active = activeIdx >= 0 ? coords[activeIdx]! : null;
    const activeHasDist = Boolean(view === "tps" && active && (active.p99 !== null || active.mean !== null));
    const tipHalfW = activeHasDist ? 74 : 46;
    const tipAnchorY = active ? Math.min(active.y, active.p99Y ?? active.y) : 0;

    const onMove = (e: PointerEvent<SVGSVGElement>) => {
      const rect = e.currentTarget.getBoundingClientRect();
      if (!rect.width) return;
      const pos = ((e.clientX - rect.left) / rect.width) * width;
      let best = 0;
      let bestD = Infinity;
      for (let i = 0; i < coords.length; i += 1) {
        const d = Math.abs(coords[i]!.x - pos);
        if (d < bestD) {
          bestD = d;
          best = i;
        }
      }
      setHoveredIdx(best);
    };

    return (
      <svg
        className="na-trend-chart"
        viewBox={`0 0 ${width} ${height}`}
        role="img"
        aria-label={view === "tps" ? "TPS 趋势" : "缓存命中率趋势"}
        onPointerMove={onMove}
        onPointerDown={onMove}
        onPointerLeave={() => setHoveredIdx(null)}
        onPointerCancel={() => setHoveredIdx(null)}
      >
        <defs>
          <linearGradient id={`na-mtrend-${uid}`} x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stopColor={strokeColor} stopOpacity="0.34" />
            <stop offset="100%" stopColor={strokeColor} stopOpacity="0.01" />
          </linearGradient>
        </defs>
        {[0, 0.5, 1].map((ratio) => {
          const y = bottom - plotH * ratio;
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
        {p99BandPath ? <path d={p99BandPath} fill={strokeColor} fillOpacity="0.11" /> : null}
        {areaPath ? <path d={areaPath} fill={`url(#na-mtrend-${uid})`} /> : null}
        {p99LinePath ? (
          <path d={p99LinePath} fill="none" stroke={strokeColor} strokeOpacity="0.55" strokeWidth="1.4" strokeDasharray="3.5 3.5" strokeLinecap="round" />
        ) : null}
        <path d={linePath} fill="none" stroke={strokeColor} strokeWidth="2.3" strokeLinecap="round" />
        {p99LinePath && !active ? (
          <g transform={`translate(${width - padRight - 118}, ${padTop + 4})`} opacity="0.82">
            <line x1="0" y1="4" x2="14" y2="4" stroke={strokeColor} strokeWidth="2" strokeLinecap="round" />
            <text x="18" y="7.5" fontSize="9.5" fill="var(--na-muted)">中位 P50</text>
            <line x1="66" y1="4" x2="80" y2="4" stroke={strokeColor} strokeOpacity="0.65" strokeWidth="1.4" strokeDasharray="3 3" strokeLinecap="round" />
            <text x="84" y="7.5" fontSize="9.5" fill="var(--na-muted)">P99</text>
          </g>
        ) : null}
        {active ? (
          <>
            <line x1={active.x} x2={active.x} y1={tipAnchorY} y2={bottom} stroke={strokeColor} strokeDasharray="3 3" opacity={0.7} />
            {active.p99Y !== null ? (
              <circle cx={active.x} cy={active.p99Y} r="3.4" fill="var(--na-paper, #fff)" stroke={strokeColor} strokeWidth="1.8" opacity={0.9} />
            ) : null}
            <circle cx={active.x} cy={active.y} r="4.5" fill={strokeColor} stroke="var(--na-paper, #fff)" strokeWidth="2.4" />
            <g transform={`translate(${Math.max(padLeft + tipHalfW, Math.min(width - padRight - tipHalfW, active.x))},${Math.max(2, tipAnchorY - 48)})`}>
              <rect x={-tipHalfW} width={tipHalfW * 2} height="40" rx="8" fill="#181c30" opacity="0.95" />
              <text y="16" textAnchor="middle" fill="#e0e7ff" fontSize="11" fontWeight="700">
                {view === "cache"
                  ? `${active.val.toFixed(1)}%`
                  : activeHasDist
                    ? `中位 ${active.val.toFixed(1)}${active.p99 !== null ? ` · P99 ${active.p99.toFixed(1)}` : ""}`
                    : `${active.val.toFixed(1)} tok/s`}
              </text>
              <text y="31" textAnchor="middle" fill="#cbd5e1" fontSize="9.5">
                {activeHasDist && active.mean !== null
                  ? `${shortBucketLabel(active.bucket)} · 均 ${active.mean.toFixed(1)} tok/s`
                  : shortBucketLabel(active.bucket)}
              </text>
            </g>
          </>
        ) : null}
        {axisTickIndices(points.length).map((idx) => {
          const x = padLeft + (points.length === 1 ? plotW / 2 : (idx / (points.length - 1)) * plotW);
          return (
            <text key={idx} x={x} y={height - 6} textAnchor="middle" fontSize="10" fill="var(--na-muted)">
              {shortBucketLabel(points[idx]!.bucket)}
            </text>
          );
        })}
      </svg>
    );
  }

  const keys = seriesKeys.length ? seriesKeys.slice(0, MULTI_HUE_SERIES.length) : ["total"];
  const maxTotal = Math.max(1, ...points.map((pt) => pt.totalTokens));
  const step = plotW / Math.max(1, points.length);
  const barW = Math.max(5, Math.min(26, step * 0.66));
  const activeIdx = hoveredIdx !== null ? Math.max(0, Math.min(hoveredIdx, points.length - 1)) : null;
  const activePt = activeIdx !== null ? points[activeIdx]! : null;

  const onMove = (e: PointerEvent<SVGSVGElement>) => {
    const rect = e.currentTarget.getBoundingClientRect();
    if (!rect.width) return;
    const pos = ((e.clientX - rect.left) / rect.width) * width;
    const rawIdx = Math.floor((pos - padLeft) / step);
    setHoveredIdx(Math.max(0, Math.min(points.length - 1, rawIdx)));
  };

  return (
    <>
      <svg
        className="na-trend-chart"
        viewBox={`0 0 ${width} ${height}`}
        role="img"
        aria-label="Token 堆叠趋势"
        onPointerMove={onMove}
        onPointerDown={onMove}
        onPointerLeave={() => setHoveredIdx(null)}
        onPointerCancel={() => setHoveredIdx(null)}
      >
        {[0, 0.5, 1].map((ratio) => {
          const y = bottom - plotH * ratio;
          return (
            <g key={ratio}>
              <line x1={padLeft} y1={y} x2={width - padRight} y2={y} stroke="var(--na-line)" strokeDasharray="3 3" />
              <text x={padLeft - 6} y={y + 4} textAnchor="end" fontSize="10" fill="var(--na-muted)">
                {compactTokens(maxTotal * ratio)}
              </text>
            </g>
          );
        })}
        {points.map((pt, idx) => {
          const x = padLeft + idx * step + (step - barW) / 2;
          let yCursor = bottom;
          const series = pt.series;
          const dimmed = activeIdx !== null && activeIdx !== idx;
          if (!series || !seriesKeys.length) {
            const h = Math.max(2, (pt.totalTokens / maxTotal) * plotH);
            return (
              <rect
                key={pt.bucket}
                x={x}
                y={bottom - h}
                width={barW}
                height={h}
                rx="3"
                fill={MULTI_HUE_SERIES[0]}
                opacity={dimmed ? 0.45 : 1}
              />
            );
          }
          return (
            <g key={pt.bucket} opacity={dimmed ? 0.45 : 1}>
              {keys.map((k, kIdx) => {
                const val = series[k] ?? 0;
                if (val <= 0) return null;
                const h = Math.max(1.5, (val / maxTotal) * plotH);
                yCursor -= h;
                return (
                  <rect
                    key={k}
                    x={x}
                    y={Math.max(padTop, yCursor)}
                    width={barW}
                    height={h}
                    rx="2"
                    fill={MULTI_HUE_SERIES[kIdx % MULTI_HUE_SERIES.length]}
                  />
                );
              })}
            </g>
          );
        })}
        {activePt && activeIdx !== null ? (
          (() => {
            const cx = padLeft + activeIdx * step + step / 2;
            const topY = bottom - (activePt.totalTokens / maxTotal) * plotH;
            return (
              <g transform={`translate(${Math.max(padLeft + 48, Math.min(width - padRight - 48, cx))},${Math.max(2, topY - 46)})`}>
                <rect x="-48" width="96" height="38" rx="8" fill="#181c30" opacity="0.95" />
                <text y="16" textAnchor="middle" fill="#a5b4fc" fontSize="11.5" fontWeight="700">
                  {compactTokens(activePt.totalTokens)}
                </text>
                <text y="30" textAnchor="middle" fill="#cbd5e1" fontSize="9.5">
                  {shortBucketLabel(activePt.bucket)}
                </text>
              </g>
            );
          })()
        ) : null}
        {axisTickIndices(points.length).map((idx) => {
          const x = padLeft + idx * step + step / 2;
          return (
            <text key={idx} x={x} y={height - 6} textAnchor="middle" fontSize="10" fill="var(--na-muted)">
              {shortBucketLabel(points[idx]!.bucket)}
            </text>
          );
        })}
      </svg>
      {seriesKeys.length > 0 ? (
        <div className="na-trend-legend">
          {keys.map((k, idx) => (
            <span key={k} className="na-trend-legend-item">
              <span className="na-trend-legend-dot" style={{ background: MULTI_HUE_SERIES[idx % MULTI_HUE_SERIES.length] }} />
              {k}
            </span>
          ))}
        </div>
      ) : null}
    </>
  );
}

// ---------------------------------------------------------------------------
// 8. Recent Activity Detail Stream Tab
// ---------------------------------------------------------------------------

function formatDur(ms?: number): string {
  if (!ms || ms <= 0) return "—";
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const sec = Math.round(ms / 1000);
  if (sec < 60) return `${sec}s`;
  const min = Math.floor(sec / 60);
  if (min < 60) return `${min}m`;
  const hr = Math.floor(min / 60);
  const rem = min % 60;
  return rem > 0 ? `${hr}h ${rem}m` : `${hr}h`;
}

export function ActivityLogPanel({
  items,
  loading,
  supported,
  hasMore,
  loadingMore,
  onLoadMore,
}: {
  items: readonly CliStatsActivityItem[];
  loading: boolean;
  supported: boolean;
  hasMore: boolean;
  loadingMore: boolean;
  onLoadMore(): void;
}) {
  if (!supported) {
    return (
      <div className="na-stats-empty" role="status">
        <strong>TokenDance 服务端尚未开启内部活动明细接口</strong>
        <span>升级 TokenDance 服务端启用 /api/internal/nex/activity 后将自动展示逐条调用记录</span>
      </div>
    );
  }
  if (loading && items.length === 0) {
    return (
      <div className="na-stats-empty" role="status">
        <strong>正在加载活动明细…</strong>
      </div>
    );
  }
  if (items.length === 0) {
    return (
      <div className="na-stats-empty" role="status">
        <strong>本周期暂无活动明细记录</strong>
      </div>
    );
  }

  return (
    <section className="na-stats-card">
      <div className="na-stats-card-head">
        <h3>最近活动明细</h3>
        <span className="na-stats-badge">{items.length} 条记录</span>
      </div>
      <div className="na-table-wrap">
        <table className="na-stats-table">
          <thead>
            <tr>
              <th>日期</th>
              <th>Agent</th>
              <th>模型</th>
              <th className="num">总 Tokens</th>
              <th className="num">消息数</th>
              <th className="num">活跃时长</th>
              <th className="num">代码行</th>
            </tr>
          </thead>
          <tbody>
            {items.map((row, idx) => (
              <tr key={`${row.date}|${row.agentId}|${row.modelId ?? ""}|${idx}`}>
                <td className="na-mono-cell">{row.date || "—"}</td>
                <td>
                  <span className="na-activity-agent">
                    <HarnessMark agentId={row.agentId} label={row.agentId} size="sm" />
                    <span>{row.agentId}</span>
                  </span>
                </td>
                <td>
                  <span className="na-model-name" title={row.modelId || ""}>
                    {row.modelId || "—"}
                  </span>
                </td>
                <td className="num">
                  <strong>{compactTokens(row.totalTokens)}</strong>
                </td>
                <td className="num">{row.messageCount !== undefined ? row.messageCount.toLocaleString() : "—"}</td>
                <td className="num">{formatDur(row.activeDurationMs)}</td>
                <td className="num">{row.generatedCodeLines > 0 ? `+${compactTokens(row.generatedCodeLines)}` : "—"}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {hasMore ? (
        <div className="na-activity-more">
          <button type="button" className="na-tcal-more" disabled={loadingMore} onClick={onLoadMore}>
            {loadingMore ? "加载中…" : "加载更多记录"}
          </button>
        </div>
      ) : null}
    </section>
  );
}
