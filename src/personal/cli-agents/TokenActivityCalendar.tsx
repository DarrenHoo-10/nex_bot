// TokenDance-inspired monthly Token activity heatmap calendar with rich multi-hue
// Prism Aurora / Sunset intensity levels (no monochrome green).
// Reused in both Settings -> 用量统计 and the NexAgent New Session page.
import { useMemo, useState } from "react";
import { ArrowUpRight, CalendarDays, ChevronLeft, ChevronRight, Flame } from "lucide-react";
import type { CliStatsCalendarDay } from "../../../shared/cli-stats";

export interface TokenActivityCalendarProps {
  days: readonly CliStatsCalendarDay[];
  streakDays?: number;
  activeDays?: number;
  /** Compact visual density for the New Session landing page. */
  compact?: boolean;
  /** Optional shortcut to jump to full Settings -> 用量统计. */
  onOpenStats?(): void;
}

function formatCompact(value: number): string {
  if (!Number.isFinite(value) || value <= 0) return "";
  if (value >= 1e9) return `${(value / 1e9).toFixed(value >= 1e10 ? 1 : 2).replace(/\.0+$/, "")}B`;
  if (value >= 1e6) return `${(value / 1e6).toFixed(value >= 1e7 ? 1 : 1).replace(/\.0$/, "")}M`;
  if (value >= 1e3) return `${(value / 1e3).toFixed(value >= 1e4 ? 0 : 1).replace(/\.0$/, "")}K`;
  return String(Math.round(value));
}

function formatMonthHeading(year: number, monthNumber: number): string {
  return `${year} 年 ${monthNumber} 月`;
}

function formatSelectedDate(date: string | undefined, today: string): string {
  if (!date) return "暂无记录";
  if (date === today) return "今天";
  const parsed = new Date(`${date}T00:00:00+08:00`);
  if (Number.isNaN(parsed.getTime())) return date;
  return parsed.toLocaleDateString("zh-CN", {
    month: "long",
    day: "numeric",
    weekday: "short",
    timeZone: "Asia/Shanghai",
  });
}

function shanghaiTodayString(): string {
  try {
    return new Intl.DateTimeFormat("en-CA", { timeZone: "Asia/Shanghai" }).format(new Date());
  } catch {
    return new Date().toISOString().slice(0, 10);
  }
}

const WEEKDAYS = ["一", "二", "三", "四", "五", "六", "日"] as const;

export function TokenActivityCalendar({
  days,
  streakDays = 0,
  activeDays: totalActiveDays,
  compact = false,
  onOpenStats,
}: TokenActivityCalendarProps) {
  const records = useMemo(
    () => days.filter((day) => /^\d{4}-\d{2}-\d{2}$/.test(day.date)).sort((a, b) => a.date.localeCompare(b.date)),
    [days],
  );
  const first = records[0]?.date;
  const last = records.at(-1)?.date;
  const shanghaiToday = useMemo(shanghaiTodayString, []);
  const latestMonth = last?.slice(0, 7) ?? shanghaiToday.slice(0, 7);

  const [chosenMonth, setChosenMonth] = useState<string | null>(null);
  const [selected, setSelected] = useState<string | null>(null);

  const month =
    chosenMonth && first && chosenMonth >= first.slice(0, 7) && chosenMonth <= latestMonth
      ? chosenMonth
      : latestMonth;

  const [year, monthNumber] = month.split("-").map(Number);
  const firstDayOfMonth = new Date(Date.UTC(year, monthNumber - 1, 1));
  const leading = (firstDayOfMonth.getUTCDay() + 6) % 7;
  const daysInMonth = new Date(Date.UTC(year, monthNumber, 0)).getUTCDate();

  const byDate = useMemo(() => new Map(records.map((d) => [d.date, d])), [records]);
  const monthRecords = useMemo(() => records.filter((d) => d.date.startsWith(month)), [records, month]);
  const litDays = useMemo(() => monthRecords.filter((d) => d.totalTokens > 0).length, [monthRecords]);
  const monthTokens = useMemo(() => monthRecords.reduce((sum, d) => sum + (d.totalTokens || 0), 0), [monthRecords]);

  // Recalculate quantile-friendly level when server returns flat levels or all 4s
  const monthMaxTokens = useMemo(
    () => Math.max(0, ...monthRecords.map((d) => d.totalTokens || 0)),
    [monthRecords],
  );

  const cellLevel = (record: CliStatsCalendarDay | undefined): number => {
    if (!record || record.totalTokens <= 0) return 0;
    if (record.level >= 1 && record.level <= 4) return record.level;
    if (monthMaxTokens <= 0) return 1;
    const ratio = record.totalTokens / monthMaxTokens;
    if (ratio >= 0.72) return 4;
    if (ratio >= 0.42) return 3;
    if (ratio >= 0.16) return 2;
    return 1;
  };

  const selectedDate =
    selected && byDate.has(selected) && selected.startsWith(month)
      ? selected
      : monthRecords.filter((d) => d.totalTokens > 0).at(-1)?.date ?? monthRecords.at(-1)?.date;
  const detail = selectedDate ? byDate.get(selectedDate) : undefined;
  const selectedTokens = detail?.totalTokens ?? 0;

  const changeMonth = (delta: number) => {
    const next = new Date(Date.UTC(year, monthNumber - 1 + delta, 1)).toISOString().slice(0, 7);
    setChosenMonth(next);
    setSelected(null);
  };

  const canPrev = Boolean(first && month > first.slice(0, 7));
  const canNext = Boolean(last && month < latestMonth);

  return (
    <section className={`na-tcal${compact ? " is-compact" : ""}`} aria-label="Token 活跃热力图">
      <div className="na-tcal-top">
        <div className="na-tcal-title">
          <CalendarDays size={15} aria-hidden="true" />
          <h3>Token 活跃热力图</h3>
        </div>
        <div className="na-tcal-badges">
          {streakDays > 0 ? (
            <span className="na-tcal-streak">
              <Flame size={12} aria-hidden="true" />
              <span>连续 {streakDays} 天</span>
            </span>
          ) : null}
          {!compact && typeof totalActiveDays === "number" && totalActiveDays > 0 ? (
            <span className="na-stats-badge">累计活跃 {totalActiveDays} 天</span>
          ) : null}
          {onOpenStats ? (
            <button type="button" className="na-tcal-more" onClick={onOpenStats}>
              <span>详细统计</span>
              <ArrowUpRight size={13} aria-hidden="true" />
            </button>
          ) : null}
        </div>
      </div>

      <div className="na-tcal-month-row">
        <div className="na-tcal-month-heading">
          <strong>{formatMonthHeading(year, monthNumber)}</strong>
          <span>已点亮 {litDays} 天</span>
        </div>
        <div className="na-tcal-nav">
          <button type="button" className="na-tcal-nav-btn" disabled={!canPrev} onClick={() => changeMonth(-1)} aria-label="上个月">
            <ChevronLeft size={15} />
          </button>
          <button type="button" className="na-tcal-nav-btn" disabled={!canNext} onClick={() => changeMonth(1)} aria-label="下个月">
            <ChevronRight size={15} />
          </button>
        </div>
      </div>

      <div className="na-tcal-weekdays" aria-hidden="true">
        {WEEKDAYS.map((label) => (
          <span key={label}>{label}</span>
        ))}
      </div>

      <div className="na-tcal-grid" role="grid" aria-label="每月 Token 用量日历">
        {Array.from({ length: leading }, (_, idx) => (
          <span key={`pad-${idx}`} className="na-tcal-pad" aria-hidden="true" />
        ))}
        {Array.from({ length: daysInMonth }, (_, idx) => {
          const dayNum = idx + 1;
          const date = `${month}-${String(dayNum).padStart(2, "0")}`;
          const record = byDate.get(date);
          const level = cellLevel(record);
          const tokens = record?.totalTokens ?? 0;
          const compactLabel = tokens > 0 ? formatCompact(tokens) : "";
          const isSelected = date === selectedDate;
          const isToday = date === shanghaiToday;

          return (
            <button
              key={date}
              type="button"
              disabled={!record}
              data-level={level}
              data-selected={isSelected ? "1" : undefined}
              data-today={isToday ? "1" : undefined}
              className={`na-tcal-cell${compactLabel ? " has-usage" : ""}`}
              aria-pressed={isSelected}
              aria-label={record ? `${date} · ${compactLabel || "0"} tokens` : `${date} · 暂无记录`}
              title={record ? `${date} · ${tokens.toLocaleString()} tokens` : `${date} · 暂无记录`}
              onClick={() => setSelected(date)}
            >
              <span className="na-tcal-num">{dayNum}</span>
              {compactLabel ? <span className="na-tcal-val">{compactLabel}</span> : <i className="na-tcal-dot" aria-hidden="true" />}
            </button>
          );
        })}
      </div>

      <div className="na-tcal-footer">
        <div className="na-tcal-legend" aria-hidden="true">
          <span>少</span>
          {[0, 1, 2, 3, 4].map((lv) => (
            <i key={lv} className="na-tcal-swatch" data-level={lv} />
          ))}
          <span>多</span>
        </div>
        <div className="na-tcal-summary" aria-live="polite">
          <span>{formatSelectedDate(selectedDate, shanghaiToday)}</span>
          <strong>{selectedTokens > 0 ? `${formatCompact(selectedTokens)} Token` : "0 Token"}</strong>
          <span className="na-tcal-sep">·</span>
          <span>本月 {monthTokens > 0 ? formatCompact(monthTokens) : "—"}</span>
        </div>
      </div>
    </section>
  );
}
