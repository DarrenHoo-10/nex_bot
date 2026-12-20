import { useEffect, useId, useMemo, useRef, useState, type SVGProps, type PointerEvent } from "react";
import { ArrowDownRight, ArrowUpRight, CheckCircle2, CircleAlert, ChevronRight, Monitor, RefreshCw, Sparkles } from "lucide-react";
import type {
  CliStatsBreakdownItem,
  CliStatsDeviceOption,
  CliStatsSkillItem,
  CliStatsSummary,
  CliStatsSyncInfo,
  CliStatsTrendPoint,
  CollectorErrorCode,
} from "../../../shared/cli-stats";
import { type tokenStack, trendSegments, trendTicks } from "./stats-series";
import { HarnessMark } from "./tokendance/HarnessMark";

const HOUR_MS = 3_600_000;
const DAY_MS = 24 * HOUR_MS;
const BEIJING_OFFSET_MS = 8 * HOUR_MS;

function usePlotWidth() {
  const ref = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(320);
  useEffect(() => {
    const el = ref.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(([entry]) => {
      if (entry?.contentRect.width) setWidth(Math.round(entry.contentRect.width));
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, []);
  return { ref, width };
}

function plotX(e: PointerEvent<SVGSVGElement>) {
  const matrix = e.currentTarget.getScreenCTM();
  if (!matrix?.a) return null;
  return new DOMPoint(e.clientX, e.clientY).matrixTransform(matrix.inverse()).x;
}

function plotInteractions(index: number, count: number, select: (idx: number | null) => void,
  inspect: (event: PointerEvent<SVGSVGElement>) => void): SVGProps<SVGSVGElement> {
  return {
    onPointerDown(event) {
      // Some WebViews match :focus-visible even on a tapped SVG. Keep focus for
      // arrow keys and blur dismissal, but let the point itself mark a tap.
      event.currentTarget.dataset.pointerFocus = "";
      event.currentTarget.focus({ preventScroll: true });
      inspect(event);
    },
    onPointerMove: inspect,
    onPointerLeave(event) { if (event.pointerType === "mouse") select(null); },
    onPointerCancel() { select(null); },
    onBlur(event) {
      delete event.currentTarget.dataset.pointerFocus;
      select(null);
    },
    onKeyDown(event) {
      delete event.currentTarget.dataset.pointerFocus;
      const next: Record<string, number> = { ArrowLeft: index - 1, ArrowRight: index + 1, Home: 0, End: count - 1 };
      if (!Object.hasOwn(next, event.key)) return;
      event.preventDefault();
      select(Math.max(0, Math.min(count - 1, next[event.key])));
    },
  };
}

const STRUCTURE_SEGMENTS = [
  { key: "cacheRead", label: "缓存读取", color: "var(--na-series-1)" },
  { key: "cacheWrite", label: "缓存写入", color: "var(--na-series-2)" },
  { key: "freshInput", label: "新输入", color: "var(--na-series-3)" },
  { key: "output", label: "输出", color: "var(--na-series-4)" },
  { key: "reasoning", label: "推理", color: "var(--na-series-5)" },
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

type AxisPoint = Pick<CliStatsTrendPoint,
  "bucket" | "totalTokens" | "inputTokens" | "outputTokens" | "cacheReadTokens" | "cacheWriteTokens" | "reasoningTokens"
> & { time: number };

function beijingMonth(time: number): number {
  const date = new Date(time + BEIJING_OFFSET_MS);
  return date.getUTCFullYear() * 12 + date.getUTCMonth();
}

function monthStart(month: number): number {
  return Date.UTC(Math.floor(month / 12), month % 12, 1) - BEIJING_OFFSET_MS;
}

// TokenDance returns only occupied buckets. Fill interior gaps for the usage
// chart and its table, without inventing samples for speed or cache hit rate.
function continuousUsage(observed: AxisPoint[], hourly: boolean, monthly: boolean): AxisPoint[] {
  const points: AxisPoint[] = [];
  const unit = hourly ? HOUR_MS : DAY_MS;
  for (const point of observed) {
    const previous = points.at(-1);
    if (previous) {
      const firstMonth = monthly ? beijingMonth(previous.time) : 0;
      const distance = monthly ? beijingMonth(point.time) - firstMonth : (point.time - previous.time) / unit;
      // Bound expansion if a malformed timestamp lies far outside the query.
      if (Number.isInteger(distance) && distance <= 1200) {
        for (let i = 1; i < distance; i++) {
          const time = monthly ? monthStart(firstMonth + i) : previous.time + i * unit;
          const iso = new Date(time + BEIJING_OFFSET_MS).toISOString();
          const bucket = iso.slice(0, monthly ? 7 : hourly ? 16 : 10).replace("T", " ");
          points.push({ time, bucket, totalTokens: 0, inputTokens: 0, outputTokens: 0,
            cacheReadTokens: 0, cacheWriteTokens: 0, reasoningTokens: 0 });
        }
      }
    }
    points.push(point);
  }
  return points;
}

interface AxisTick {
  time: number;
  label: string;
}

function buildTrendAxis(
  rawPoints: readonly CliStatsTrendPoint[],
  tickCount: number,
  granularity?: string,
): { points: AxisPoint[]; ticks: AxisTick[]; start: number; span: number; hourly: boolean; monthly: boolean } {
  const observed: AxisPoint[] = rawPoints
    .map((pt) => ({ ...pt, time: parseBucketTime(pt.bucket) }))
    .filter((pt) => Number.isFinite(pt.time))
    .sort((a, b) => a.time - b.time);

  if (!observed.length) {
    return { points: [], ticks: [], start: 0, span: 0, hourly: false, monthly: false };
  }

  const start = observed[0]!.time;
  const end = observed[observed.length - 1]!.time;
  const span = end - start;
  const monthly = granularity === "month" || observed.every((pt) => /^\d{4}-\d{2}$/.test(pt.bucket));
  const hourly = !monthly && granularity !== "day" && (granularity === "hour" || observed.some((pt) => /[ T]\d{2}:/.test(pt.bucket)));
  const points = continuousUsage(observed, hourly, monthly);
  const unit = hourly ? HOUR_MS : DAY_MS;
  const step = Math.max(1, Math.ceil(span / Math.max(1, tickCount - 1) / unit)) * unit;

  const times: number[] = [start];
  if (monthly) {
    const firstMonth = beijingMonth(start);
    const lastMonth = beijingMonth(end);
    const mStep = Math.max(1, Math.ceil((lastMonth - firstMonth) / Math.max(1, tickCount - 1)));
    for (let m = firstMonth + mStep; m < lastMonth; m += mStep) {
      times.push(monthStart(m));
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
  summary?: CliStatsSummary;
  granularity?: string;
  unavailable?: boolean;
  onRetry(): void;
  loading: boolean;
}

export function TokenTrajectoryCard({ points, summary, granularity, unavailable, onRetry, loading }: TokenTrajectoryCardProps) {
  const uid = useId().replace(/:/g, "");
  const [chartMode, setChartMode] = useState<"total" | "structure">("total");
  const [hoveredIdx, setHoveredIdx] = useState<number | null>(null);
  const { ref: wrapRef, width: svgWidth } = usePlotWidth();

  const tickCount = Math.max(2, Math.min(7, Math.floor((svgWidth - 50) / 96)));
  const axis = useMemo(() => buildTrendAxis(points, tickCount, granularity), [points, tickCount, granularity]);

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
  const padTop = 54;
  const padBottom = 28;
  const left = 58;
  const plotWidth = Math.max(1, svgWidth - left - 14);
  const bottom = height - padBottom;
  const plotH = bottom - padTop;

  const timeX = (t: number) => left + (axis.span === 0 ? 0.5 : (t - axis.start) / axis.span) * plotWidth;
  const maxVal = Math.max(1, ...axis.points.map((pt) => pt.totalTokens));
  const valY = (v: number) => bottom - (Math.max(0, v) / maxVal) * plotH;

  const coords = axis.points.map((pt) => ({ x: timeX(pt.time), y: valY(pt.totalTokens) }));
  const linePath = chartMode === "total" && coords.length > 1 ? smoothSplinePath(coords) : "";

  const activeIdx =
    hoveredIdx !== null && axis.points.length > 0 ? Math.max(0, Math.min(hoveredIdx, axis.points.length - 1)) : -1;
  const activePoint = activeIdx >= 0 ? axis.points[activeIdx] : null;
  const activeCoord = activeIdx >= 0 ? coords[activeIdx] : null;
  const activeStruct = activePoint ? splitPointStructure(activePoint) : null;

  const handlePointer = (e: PointerEvent<SVGSVGElement>) => {
    if (!axis.points.length) return;
    const pos = plotX(e);
    if (pos == null) return;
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

  const barStep = coords.reduce((min, pt, i) => {
    const gap = i > 0 ? pt.x - coords[i - 1].x : 0;
    return gap > 0 ? Math.min(min, gap) : min;
  }, 30);
  const barW = Math.min(22, barStep * 0.75);

  return (
    <section className="na-stats-card na-traj-card">
      <div className="na-stats-card-head">
        <div className="na-traj-title-block">
          <h3>Token 用量趋势</h3>
          {!unavailable && axis.points.length > 0 && <span>{granLabel} · UTC+8</span>}
        </div>
        {!unavailable && axis.points.length > 0 && <div className="na-stats-seg" role="group" aria-label="轨迹视图">
          <button type="button" aria-pressed={chartMode === "total"} onClick={() => setChartMode("total")}>
            总用量曲线
          </button>
          <button type="button" aria-pressed={chartMode === "structure"} onClick={() => setChartMode("structure")}>
            结构堆叠
          </button>
        </div>}
      </div>

      <div className="na-traj-canvas" ref={wrapRef}>
        {unavailable || axis.points.length === 0 ? (
          <div className="na-traj-empty">
            {unavailable ? "趋势加载失败" : "当前周期暂无趋势数据"}
            {unavailable && <button className="na-tcal-more" type="button" disabled={loading} onClick={onRetry}>重试</button>}
          </div>
        ) : (
          <svg
            className="na-traj-svg"
            viewBox={`0 0 ${svgWidth} ${height}`}
            style={{ height }}
            role="slider" tabIndex={0} aria-readonly="true"
            aria-label={`Token 用量趋势，共 ${compactTokens(headlineTotal)} Token`}
            aria-valuemin={0} aria-valuemax={axis.points.length - 1} aria-valuenow={Math.max(0, activeIdx)}
            aria-valuetext={activePoint ? `${activePoint.bucket} · ${compactTokens(activePoint.totalTokens)} Token` : undefined}
            {...plotInteractions(activeIdx, axis.points.length, setHoveredIdx, handlePointer)}
            onFocus={() => setHoveredIdx((current) => current ?? 0)}
          >
            <defs>
              <linearGradient id={`na-traj-fill-${uid}`} x1="0" y1="0" x2="0" y2="1">
                <stop offset="0%" stopColor="var(--na-accent)" stopOpacity="0.16" />
                <stop offset="100%" stopColor="var(--na-accent)" stopOpacity="0.01" />
              </linearGradient>
            </defs>

            {(maxVal > 1 ? [0, 0.5, 1] : [0, 1]).map((ratio) => (
              <g key={ratio}>
                <line x1={left - 10} x2={svgWidth - 2} y1={valY(maxVal * ratio)} y2={valY(maxVal * ratio)} stroke="var(--na-line)" />
                <text x={left - 14} y={valY(maxVal * ratio) + 4} textAnchor="end" fill="var(--na-muted)" fontSize="var(--stats-caption)">
                  {compactTokens(maxVal * ratio)}
                </text>
              </g>
            ))}

            {chartMode === "total" ? (
              coords.length === 1 ? <circle cx={coords[0].x} cy={coords[0].y} r="4" fill="var(--na-accent)" /> : (
                <g>
                  <path d={`${linePath} L ${coords[coords.length - 1].x} ${bottom} L ${coords[0].x} ${bottom} Z`}
                    fill={`url(#na-traj-fill-${uid})`} />
                  <path d={linePath} fill="none" stroke="var(--na-accent)" strokeWidth="2" strokeLinecap="round" />
                </g>
              )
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
                      const h = (rawV / maxVal) * plotH;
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
                  stroke="var(--na-accent)"
                  strokeDasharray="3 4"
                  opacity={0.75}
                />
                <circle
                  cx={activeCoord.x}
                  cy={activeCoord.y}
                  r="4.8"
                  fill="var(--na-accent)"
                  stroke="var(--na-paper, #ffffff)"
                  strokeWidth="2.6"
                />
                <g
                  transform={`translate(${Math.max(54, Math.min(svgWidth - 54, activeCoord.x))},${Math.max(2, activeCoord.y - 52)})`}
                  aria-hidden="true"
                >
                  <rect x="-48" width="96" height="42" rx="8" fill="var(--na-paper)" stroke="var(--na-line)" />
                  <text y="17" textAnchor="middle" fill="var(--na-ink)" fontSize="var(--stats-body)" fontWeight="600">
                    {compactTokens(activePoint.totalTokens)}
                  </text>
                  <text y="33" textAnchor="middle" fill="var(--na-muted)" fontSize="var(--stats-caption)">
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
                fontSize="var(--stats-caption)"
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

      {axis.points.length > 0 && <TrendTable points={axis.points} labels={["总 Tokens", ...STRUCTURE_SEGMENTS.map((seg) => seg.label)]}
        values={axis.points.map((point) => {
          const structure = splitPointStructure(point);
          return [point.totalTokens, ...STRUCTURE_SEGMENTS.map((seg) => structure[seg.key])];
        })} />}
    </section>
  );
}

// ---------------------------------------------------------------------------
// Agent and model breakdowns share one compact, directly labelled ranking.
// A selectable row always represents exactly one API key, never a group of aliases.
function UsageRanking({ items, selected, onSelect, agents }: {
  items: readonly CliStatsBreakdownItem[];
  selected: string;
  onSelect(key: string): void;
  agents: boolean;
}) {
  const [expanded, setExpanded] = useState(false);
  const all = items.filter((item) => item.totalTokens > 0).sort((a, b) => b.totalTokens - a.totalTokens);
  const total = all.reduce((sum, item) => sum + item.totalTokens, 0);
  const limit = 7;
  const rows = expanded ? all : all.filter((item, i) => i < limit || item.key === selected);
  const names = new Set<string>();
  const duplicates = new Set<string>();
  for (const { name } of all) {
    if (names.has(name)) duplicates.add(name);
    names.add(name);
  }
  return (
    <section className="na-stats-card">
      <div className="na-stats-card-head">
        <h3>{agents ? "Agent 构成" : "模型占比"}</h3>
        {all.length > limit ? (
          <button type="button" className="na-tcal-more" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
            {expanded ? "收起" : `全部 ${all.length} 项`}
          </button>
        ) : <span className="na-stats-badge">{all.length} 个{agents ? "来源" : "模型"}</span>}
      </div>
      {!rows.length ? <div className="na-traj-empty">{agents ? "暂无 Agent 用量数据" : "当前周期暂无模型记录"}</div> : (
        <ul className="na-mshare-list">
          {rows.map((item) => {
            const active = item.key === selected;
            const pct = item.share > 0 ? (item.share <= 1 ? item.share * 100 : item.share) : (100 * item.totalTokens) / total;
            const label = !agents || duplicates.has(item.name) || !item.name ? item.key : item.name;
            return (
              <li key={item.key}>
                <button type="button" className="na-mshare-row" aria-pressed={active}
                  onClick={() => onSelect(active ? "" : item.key)} title={item.key}>
                  <span className="na-mshare-name">{agents && <HarnessMark agentId={item.key} label={item.name} size="sm" />}{label}</span>
                  <b className="na-mshare-pct">{pct < 0.1 ? "<0.1%" : `${pct.toFixed(1)}%`}</b>
                  <span className="na-mshare-tok">{compactTokens(item.totalTokens)}</span>
                  <span className="na-mshare-bar"><i style={{ width: `${Math.min(100, pct)}%` }} /></span>
                </button>
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}

export function AgentShareCard({ agents, selectedAgent, onSelectAgent }: {
  agents: readonly CliStatsBreakdownItem[]; selectedAgent: string; onSelectAgent(key: string): void;
}) {
  return <UsageRanking items={agents} selected={selectedAgent} onSelect={onSelectAgent} agents />;
}

export function ModelShareCard({ models, selectedModel, onSelectModel }: {
  models: readonly CliStatsBreakdownItem[]; selectedModel: string; onSelectModel(key: string): void;
}) {
  return <UsageRanking items={models} selected={selectedModel} onSelect={onSelectModel} agents={false} />;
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

const COLLECTOR_ERROR_LABELS: Record<CollectorErrorCode, string> = {
  lock_held: "采集锁被旧版 TokenDance 占用",
  register_conflict: "设备注册冲突（账号不匹配）",
  register_unauthorized: "采集凭据已过期，正在重试",
  bootstrap_failed: "统计通道引导失败",
  crashed: "采集进程异常退出",
};

export function DeviceSyncCard({
  sync,
  devices,
}: {
  sync?: CliStatsSyncInfo;
  devices: readonly CliStatsDeviceOption[];
}) {
  const hasActiveDeviceError = devices.some(
    (d) => d.online !== false && Boolean(d.collectorError && COLLECTOR_ERROR_LABELS[d.collectorError]),
  );
  const baseStatus = sync?.status ?? (sync?.lastCommittedAt ? "healthy" : "unknown");
  const status = hasActiveDeviceError ? "warning" : baseStatus;
  const onlineCount = devices.filter((d) => d.online === true).length;

  return (
    <section className="na-stats-card na-sync-card">
      <div className="na-stats-card-head">
        <h3>
          <RefreshCw size={14} className="na-inline-icon" /> 设备与同步
        </h3>
        <span className={`na-sync-pill is-${status}`}>
          {status === "healthy" ? <CheckCircle2 size={12} /> : <CircleAlert size={12} />}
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
          <span>采集设备</span>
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
            const errorLabel = dev.collectorError ? COLLECTOR_ERROR_LABELS[dev.collectorError] : null;
            const healthy =
              dev.online !== false &&
              dev.installationStatus !== "disabled" &&
              dev.installationStatus !== "revoked" &&
              !errorLabel;
            return (
              <div key={dev.installationId} className="na-sync-device">
                <Monitor size={15} className="na-sync-dev-icon" />
                <div className="na-sync-dev-info">
                  <strong>{dev.deviceName?.trim() || `${dev.osType} (${dev.installationId.slice(0, 6)})`}</strong>
                  {errorLabel ? (
                    <span className="na-sync-dev-error" title={meta ? `${errorLabel} · ${meta}` : errorLabel}>
                      {errorLabel}
                    </span>
                  ) : (
                    <span>{meta || "采集设备"}</span>
                  )}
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

type Readings = (number | null)[][];

function TrendTable({ points, labels, values }: {
  points: readonly { bucket: string }[];
  labels: string[];
  values: Readings;
}) {
  const [open, setOpen] = useState(false);
  return (
    <details className="na-trend-table" onToggle={(e) => setOpen(e.currentTarget.open)}>
      <summary>数据明细</summary>
      {open && <div className="na-table-wrap">
        <table className="na-stats-table records-table rt-compact">
          <thead><tr><th>时间</th>{labels.map((label, i) => <th className="num" key={i}>{label}</th>)}</tr></thead>
          <tbody>{points.map((point, i) => (
            <tr key={point.bucket}>
              <th scope="row">{point.bucket}</th>
              {values[i].map((v, j) => <td className="num" key={j}>{v == null ? "—" : v.toLocaleString()}</td>)}
            </tr>
          ))}</tbody>
        </table>
      </div>}
    </details>
  );
}

function shortBucketLabel(bucket: string): string {
  if (bucket.length >= 16 && /[ T]\d{2}:/.test(bucket)) return bucket.slice(5, 16).replace("T", " ").replace("-", ".");
  return bucket.length >= 10 ? bucket.slice(5, 10).replace("-", ".") : bucket;
}

function lineSeries(values: (number | null)[], x: (i: number) => number, y: (v: number) => number,
  color: string, dashed = false) {
  return trendSegments(values).map((segment) => {
    const coords = segment.map((i) => ({ x: x(i), y: y(values[i]!) }));
    if (coords.length === 1) return <circle key={segment[0]} cx={coords[0].x} cy={coords[0].y} r={4} fill={color} />;
    return <path key={segment[0]} d={smoothSplinePath(coords)} fill="none" stroke={color}
      strokeWidth={2} strokeDasharray={dashed ? "4 4" : undefined} strokeLinecap="round" />;
  });
}

export function InteractiveModelsTrendChart({ points, breakdown, view }: {
  points: readonly CliStatsTrendPoint[];
  breakdown: ReturnType<typeof tokenStack>;
  view: ModelsTrendView;
}) {
  const { ref, width } = usePlotWidth();
  const [cursor, setCursor] = useState<number | null>(null);
  const tps = view === "tps";
  const cache = view === "cache";
  const stack = tps || cache ? null : breakdown;
  const last = points.length - 1;
  const left = 53;
  const plotWidth = Math.max(1, width - left - 10);
  const top = 12;
  const bottom = 157;
  const height = 185;
  const step = plotWidth / Math.max(1, points.length);
  const barWidth = Math.min(28, step * 0.76);
  const x = (i: number) => left + (stack || last === 0 ? (i + 0.5) * step : (i / last) * plotWidth);
  const values = points.map((p) => {
    if (tps) return p.outputTps.p50 ?? p.outputTps.value;
    if (!cache) return p.totalTokens;
    const v = p.cacheHitRate.value;
    return v == null ? null : v <= 1 ? v * 100 : v;
  });
  const p99 = points.map((p) => tps ? p.outputTps.p99 ?? null : null);
  const max = cache ? 100 : Math.max(1, ...values.map((v) => v ?? 0), ...p99.map((v) => v ?? 0));
  const y = (v: number) => bottom - (v / max) * (bottom - top);
  const selected = cursor == null || cursor > last ? null : cursor;
  const index = selected ?? last;
  const point = points[index];
  const format = (v: number | null | undefined) => v == null ? "—" : v.toFixed(1);
  const title = cache ? "缓存命中率" : tps ? "输出速度" : "Token 用量";
  const activeValue = point && values[index] != null ? (stack ? `${compactTokens(point.totalTokens)} Token`
    : cache ? `${format(values[index])}%`
    : `${point.outputTps.p50 != null ? "中位 " : ""}${format(values[index])} tok/s`) : "无采样";
  const inspect = (e: PointerEvent<SVGSVGElement>) => {
    const pos = plotX(e);
    if (pos == null) return;
    const i = stack ? Math.floor((pos - left) / step) : Math.round(((pos - left) / plotWidth) * last);
    setCursor(Math.max(0, Math.min(last, i)));
  };
  const color = tps ? "var(--na-chart-tps)" : "var(--na-chart-cache)";
  const singleDay = points.length > 1 && points[0].bucket.slice(0, 10) === points[last].bucket.slice(0, 10);
  const tickIndices = trendTicks(points.length, plotWidth);
  const dist = tps && points.some((p) => p.outputTps.mean != null || p.outputTps.p99 != null);
  const hasP99 = p99.some((v) => v != null);
  const labels = stack ? stack.labels : cache ? ["缓存命中率 (%)"] : ["TPS", "均值", "P99"];
  const readings = stack?.values ?? values.map((v, i) => cache ? [v] : [v, points[i].outputTps.mean ?? null, p99[i]]);
  return (
    <div className="na-trend-plot" ref={ref}>
      {!point || (!hasP99 && !values.some((v) => v != null)) ? <div className="na-traj-empty">{point ? `暂无${title}采样` : "暂无趋势数据"}</div> : <>
        <div className="na-trend-readout">
          <span>{shortBucketLabel(point.bucket)}</span><strong>{activeValue}</strong>
          {dist && <span>均值 {format(point.outputTps.mean)} · P99 {format(p99[index])}</span>}
        </div>
        <svg className="na-trend-chart" viewBox={`0 0 ${width} ${height}`} height={height}
          role="slider" tabIndex={0} aria-readonly="true" aria-label={`${title}趋势`} aria-valuemin={0}
          aria-valuemax={last} aria-valuenow={index} aria-valuetext={`${point.bucket} · ${activeValue}`}
          {...plotInteractions(index, points.length, setCursor, inspect)}>
          {(max > 1 ? [0, 0.5, 1] : [0, 1]).map((ratio) => (
            <g key={ratio}>
              <line x1={left} x2={width - 10} y1={y(max * ratio)} y2={y(max * ratio)} stroke="var(--na-line)" />
              <text x={left - 6} y={y(max * ratio) + 4} textAnchor="end">
                {stack ? compactTokens(max * ratio) : `${Math.round(max * ratio)}${cache ? "%" : ""}`}
              </text>
            </g>
          ))}
          {stack ? stack.values.map((row, i) => {
            let total = 0;
            return <g key={points[i].bucket} opacity={selected == null || selected === i ? 1 : 0.45}>
              {row.map((v, j) => {
                if (v <= 0) return null;
                const base = y(total);
                total += v;
                return <rect key={j} x={x(i) - barWidth / 2} width={barWidth} y={y(total)}
                  height={base - y(total)} fill={stack.colors[j]} />;
              })}
            </g>;
          }) : <>
            {tps && trendSegments(p99.map((v, i) => points[i].outputTps.p50 == null ? null : v)).map((part) => {
              if (part.length < 2) return null;
              const path = (series: (number | null)[], indices: number[]) => indices.map((i) => `${x(i)},${y(series[i]!)}`).join(" ");
              return <polygon key={part[0]} points={`${path(p99, part)} ${path(values, [...part].reverse())}`} fill={color} opacity={0.09} />;
            })}
            {lineSeries(values, x, y, color)}
            {tps && lineSeries(p99, x, y, color, true)}
            {selected != null && <line x1={x(index)} x2={x(index)} y1={top} y2={bottom} stroke="var(--na-muted)" opacity={0.5} />}
            {[values[index], p99[index]].map((v, i) => v != null && <circle key={i} cx={x(index)} cy={y(v)} r={4}
              fill={i ? "var(--na-paper)" : color} stroke={i ? color : "var(--na-paper)"} strokeWidth={2} />)}
          </>}
          {tickIndices.map((i) => (
            <text key={i} x={x(i)} y={height - 5} textAnchor={last === 0 ? "middle" : i === 0 ? "start" : i === last ? "end" : "middle"}>
              {singleDay && /[ T]\d{2}:/.test(points[i].bucket) ? points[i].bucket.slice(11, 16) : shortBucketLabel(points[i].bucket)}
            </text>
          ))}
        </svg>
        {stack && <div className="na-trend-legend">
          {stack.labels.map((label, i) => <span key={i} className="na-trend-legend-item">
            <i className="na-trend-legend-dot" style={{ background: stack.colors[i] }} />{label}
            <strong>{compactTokens(stack.values[index][i])}</strong>
          </span>)}
        </div>}
        {hasP99 && <div className="na-trend-legend">实线 · TPS　虚线 · P99</div>}
        <TrendTable points={points} labels={labels} values={readings} />
      </>}
    </div>
  );
}
