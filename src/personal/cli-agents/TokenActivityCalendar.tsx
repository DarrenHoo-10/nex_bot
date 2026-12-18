// Monthly Token activity heatmap calendar with skin-harmonized tonal ramps,
// quantile intensity scaling, dated cells (token-only in compact mode), and tooltips.
// Reused in both Settings -> 用量统计 and the NexAgent New Session page.
import { useEffect, useMemo, useState } from "react";
import { CalendarDays, ChevronLeft, ChevronRight, Flame } from "lucide-react";
import type { CliStatsCalendarDay } from "../../../shared/cli-stats";
import { shanghaiDate, untilShanghaiMidnight } from "../todo/calendar-model";

export interface TokenActivityCalendarProps {
  days: readonly CliStatsCalendarDay[];
  streakDays?: number;
  longestStreakDays?: number;
  activeDays?: number;
  /** Compact visual density for the New Session landing page. */
  compact?: boolean;
  /** Controlled active date (YYYY-MM-DD), e.g. when StatsDashboard is inspecting one day. */
  selectedDate?: string | null;
  /** Invoked when the user clicks a recorded day cell (YYYY-MM-DD). */
  onSelectDate?(date: string): void;
}

const WEEKDAYS = ["一", "二", "三", "四", "五", "六", "日"] as const;
const WEEKDAY_NAMES = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"] as const;

function formatCompact(value: number): string {
  if (!Number.isFinite(value) || value <= 0) return "";
  if (value >= 1e9) return `${(value / 1e9).toFixed(value >= 1e10 ? 1 : 2).replace(/\.0+$/, "")}B`;
  if (value >= 1e6) return `${Math.round(value / 1e6)}M`;
  if (value >= 1e3) return `${Math.round(value / 1e3)}K`;
  return String(Math.round(value));
}

function formatMonthHeading(year: number, monthNumber: number): string {
  return `${year} 年 ${monthNumber} 月`;
}

function parseYmd(date: string): { year: number; month: number; day: number; weekday: string } | null {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(date);
  if (!match) return null;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const weekday = WEEKDAY_NAMES[new Date(Date.UTC(year, month - 1, day)).getUTCDay()] ?? "";
  return { year, month, day, weekday };
}

function formatFullDate(date: string, today: string): string {
  const parts = parseYmd(date);
  if (!parts) return date;
  const base = `${parts.year}年${parts.month}月${parts.day}日 ${parts.weekday}`;
  return date === today ? `${base} · 今天` : base;
}

function formatSelectedDate(date: string | undefined, today: string): string {
  if (!date) return "暂无记录";
  if (date === today) return "今天";
  const parts = parseYmd(date);
  if (!parts) return date;
  return `${parts.month}月${parts.day}日 ${parts.weekday}`;
}

export function useStatsToday() {
  const [today, setToday] = useState(() => shanghaiDate());
  useEffect(() => {
    let timer: number;
    const update = () => {
      window.clearTimeout(timer);
      setToday(shanghaiDate());
      timer = window.setTimeout(update, untilShanghaiMidnight() + 100);
    };
    update();
    document.addEventListener("visibilitychange", update);
    return () => {
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", update);
    };
  }, []);
  return today;
}

function buildLevelClassifier(records: readonly CliStatsCalendarDay[]): (record: CliStatsCalendarDay | undefined) => number {
  const positives = records
    .map((d) => d.totalTokens)
    .filter((v) => Number.isFinite(v) && v > 0)
    .sort((a, b) => a - b);

  return (record) => {
    if (!record || !Number.isFinite(record.totalTokens) || record.totalTokens <= 0) return 0;
    const n = positives.length;
    if (n === 0) return 0;
    const min = positives[0];
    const max = positives[n - 1];
    if (max <= min) return Math.max(1, Math.min(4, record.level || 2));
    if (n < 4) {
      const ratio = record.totalTokens / max;
      if (ratio >= 0.8) return 4;
      if (ratio >= 0.5) return 3;
      if (ratio >= 0.25) return 2;
      return 1;
    }
    const q1 = positives[Math.floor((n - 1) * 0.25)];
    const q2 = positives[Math.floor((n - 1) * 0.55)];
    const q3 = positives[Math.floor((n - 1) * 0.82)];
    if (record.totalTokens > q3) return 4;
    if (record.totalTokens > q2) return 3;
    if (record.totalTokens > q1) return 2;
    return 1;
  };
}

export function TokenActivityCalendar({
  days,
  streakDays = 0,
  longestStreakDays = 0,
  activeDays: totalActiveDays,
  compact = false,
  selectedDate,
  onSelectDate,
}: TokenActivityCalendarProps) {
  const records = useMemo(
    () => days.filter((day) => /^\d{4}-\d{2}-\d{2}$/.test(day.date)).sort((a, b) => a.date.localeCompare(b.date)),
    [days],
  );
  const first = records[0]?.date;
  const last = records.at(-1)?.date;
  const shanghaiToday = useStatsToday();
  const latestMonth = last?.slice(0, 7) ?? shanghaiToday.slice(0, 7);

  const [chosenMonth, setChosenMonth] = useState<string | null>(() =>
    selectedDate && /^\d{4}-\d{2}-\d{2}$/.test(selectedDate) ? selectedDate.slice(0, 7) : null,
  );
  const [selected, setSelected] = useState<string | null>(null);
  const [hoveredDate, setHoveredDate] = useState<string | null>(null);

  useEffect(() => {
    if (selectedDate && /^\d{4}-\d{2}-\d{2}$/.test(selectedDate)) {
      setChosenMonth(selectedDate.slice(0, 7));
    }
  }, [selectedDate]);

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

  // Quantile-based scaling across active days so light, medium, heavy, and peak days remain visually distinct.
  const cellLevel = useMemo(() => buildLevelClassifier(records), [records]);

  const effectiveSelected = selectedDate !== undefined ? selectedDate : selected;
  const activeSelected = effectiveSelected && byDate.has(effectiveSelected) && effectiveSelected.startsWith(month) ? effectiveSelected : null;
  const summaryDate =
    activeSelected ?? monthRecords.filter((d) => d.totalTokens > 0).at(-1)?.date ?? monthRecords.at(-1)?.date;
  const detail = summaryDate ? byDate.get(summaryDate) : undefined;
  const selectedTokens = detail?.totalTokens ?? 0;

  const changeMonth = (delta: number) => {
    const next = new Date(Date.UTC(year, monthNumber - 1 + delta, 1)).toISOString().slice(0, 7);
    setChosenMonth(next);
    setSelected(null);
    setHoveredDate(null);
  };

  const canPrev = Boolean(first && month > first.slice(0, 7));
  const canNext = Boolean(last && month < latestMonth);

  return (
    <section className={`na-tcal${compact ? " is-compact" : ""}`} aria-label="Token 活跃热力图">
      <div className="na-tcal-top">
        <div className="na-tcal-title">
          <CalendarDays size={15} aria-hidden="true" />
          <h3>Token 活跃热力图</h3>
          {streakDays > 0 ? (
            <span className="na-tcal-streak">
              <Flame size={12} aria-hidden="true" />
              <span>连续 {streakDays} 天</span>
            </span>
          ) : null}
        </div>
        <div className="na-tcal-badges">
          {!compact && longestStreakDays > 0 && <span className="na-stats-badge">最长连续 {longestStreakDays} 天</span>}
          {!compact && typeof totalActiveDays === "number" && totalActiveDays > 0 ? (
            <span className="na-stats-badge">累计活跃 {totalActiveDays} 天</span>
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
          const colIdx = (leading + idx) % 7;
          const tooltipAlign = colIdx === 0 ? "start" : colIdx === 6 ? "end" : "center";
          const record = byDate.get(date);
          const level = cellLevel(record);
          const tokens = record?.totalTokens ?? 0;
          const compactLabel = tokens > 0 ? formatCompact(tokens) : "";
          const isSelected = activeSelected === date;
          const isHovered = hoveredDate === date;
          const isToday = date === shanghaiToday;
          const fullDate = formatFullDate(date, shanghaiToday);
          const tooltipUsage = record
            ? tokens > 0
              ? `${tokens.toLocaleString("en-US")} Token`
              : "0 Token"
            : "暂无记录";

          return (
            <button
              key={date}
              type="button"
              data-level={level}
              data-empty={!record ? "1" : undefined}
              data-selected={isSelected ? "1" : undefined}
              data-today={isToday ? "1" : undefined}
              className={`na-tcal-cell${compactLabel ? " has-usage" : ""}`}
              aria-pressed={isSelected}
              aria-disabled={!record || undefined}
              aria-label={`${fullDate} · ${record ? (compactLabel ? `${compactLabel} Token` : "0 Token") : "暂无记录"}`}
              onPointerEnter={(e) => {
                if (e.pointerType === "mouse" && !window.matchMedia?.("(any-hover: none)").matches) setHoveredDate(date);
              }}
              onPointerLeave={() => setHoveredDate((cur) => (cur === date ? null : cur))}
              onFocus={(e) => {
                if (!window.matchMedia?.("(any-hover: none)").matches && e.currentTarget.matches(":focus-visible")) setHoveredDate(date);
              }}
              onBlur={() => setHoveredDate((cur) => (cur === date ? null : cur))}
              onClick={() => {
                setHoveredDate(null);
                if (!record) return;
                if (onSelectDate) {
                  onSelectDate(date);
                  return;
                }
                setSelected((cur) => (cur === date ? null : date));
              }}
            >
              {!compact && <span className="na-tcal-day">{dayNum}</span>}
              {compactLabel ? <span className="na-tcal-val">{compactLabel}</span> : null}
              {isHovered ? (
                <span className="na-tcal-tip" data-align={tooltipAlign} role="tooltip">
                  <span className="na-tcal-tip-date">{fullDate}</span>
                  <span className="na-tcal-tip-val">{tooltipUsage}</span>
                </span>
              ) : null}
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
          <span>{formatSelectedDate(summaryDate, shanghaiToday)}</span>
          <strong>{selectedTokens > 0 ? `${formatCompact(selectedTokens)} Token` : "0 Token"}</strong>
          <span className="na-tcal-sep">·</span>
          <span>本月 {monthTokens > 0 ? formatCompact(monthTokens) : "—"}</span>
        </div>
      </div>
    </section>
  );
}
