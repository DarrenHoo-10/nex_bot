import { useLayoutEffect, useRef, type CSSProperties } from "react";
import { ChevronRight, CircleAlert } from "lucide-react";
import type { CliSessionKey } from "../../../shared/cli-agents";
import { BrandMark } from "../components/BrandMark";
import type { FloatPreferences, FloatRect } from "./float-bridge";
import { requestPreview, type FloatRow } from "./float-sessions";
import { remainingLabel, useFloatUsage } from "./float-usage";
import { AGENT_LABEL } from "./session-model";
import { HarnessMark } from "./tokendance/HarnessMark";
import type { useFloatWindow } from "./use-float-window";
import "./tokendance/marks.css";

interface DockProps {
  window: ReturnType<typeof useFloatWindow>;
  preferences?: FloatPreferences;
  running: FloatRow[];
  waiting: FloatRow[];
  unread: FloatRow[];
  loaded: boolean;
  disconnected: boolean;
  summary: string;
  open(key: CliSessionKey): void;
  list(): void;
  retry(): void;
  measure(height: number): void;
}

function rect({ x, y, width, height }: FloatRect): CSSProperties {
  return { left: x, top: y, width, height };
}

function UsageRing({ value }: { value?: number }) {
  const tone = value === undefined ? "unknown" : value <= 5 ? "critical" : value <= 25 ? "low" : "normal";
  return <svg className="float-ring" data-tone={tone} viewBox="0 0 54 54" aria-hidden="true">
    <circle cx="27" cy="27" r="24.75" className="float-track"/>
    {value !== undefined && value > 0 && <circle cx="27" cy="27" r="24.75" pathLength={100}
      strokeDasharray={`${value} ${100 - value}`} strokeLinecap={value === 100 ? "butt" : "round"}/>}
  </svg>;
}

function Task({ row, open }: { row: FloatRow; open: DockProps["open"] }) {
  const waiting = row.tone === "waiting";
  return <button type="button" className="float-row" data-tone={row.tone} onClick={() => open(row.key)}>
    {waiting ? <CircleAlert size={18}/> : <HarnessMark agentId={row.session.engine}/>}
    <span className="float-row-text"><strong title={row.title}>{row.title}</strong>
      <small>{row.request ? requestPreview(row.request) : `${AGENT_LABEL[row.session.engine]} · ${row.label}`}</small>
    </span>
    <ChevronRight size={14}/>
  </button>;
}

export function FloatDock({ window: { layout, expanded, dock }, preferences, running, waiting, unread, loaded,
  disconnected, summary, open, list, retry, measure }: DockProps) {
  const content = useRef<HTMLDivElement>(null);
  const available = loaded && !disconnected;
  const usage = useFloatUsage(preferences, available);
  const showUsage = preferences?.usage;
  const activity = waiting.length + running.length + unread.length;
  const mark = disconnected ? "offline" : !loaded ? undefined : waiting.length ? "waiting" : unread.length ? "unread" : undefined;
  useLayoutEffect(() => {
    const node = content.current;
    if (!node) return;
    const resize = () => measure(Math.ceil(node.getBoundingClientRect().height) + 12);
    resize();
    const observer = new ResizeObserver(resize);
    observer.observe(node);
    return () => {
      observer.disconnect();
      // A task can finish while the card is closed. Never reopen at its old height.
      measure(0);
    };
  }, [expanded, measure]);

  function metric(period: "week" | "fiveHour", label: string) {
    const win = period === "week" ? usage.weekly : usage.fiveHour;
    const value = win?.remainingPercent;
    return <div title={[usage.title, win?.resetsIn && `${win.resetsIn}后重置`].filter(Boolean).join(" · ")}>
      {label}<strong>{preferences?.period === period && <UsageRing value={value}/>}{remainingLabel(value)}</strong>
    </div>;
  }
  return <>
    <button type="button" className="float-surface float-dock" data-float-drag="" {...dock}
      style={layout && rect(layout.body)} aria-label={`全部会话，${summary}`} aria-expanded={expanded} onClick={list}>
      <span className="float-pill">
        <BrandMark size={showUsage ? 36 : 38} agent/>
        {showUsage && <UsageRing value={usage.ring}/>}
        {available && running.length > 0 && <b className="float-badge">{running.length > 99 ? "99+" : running.length}</b>}
        {mark && <i className="float-mark-dot" data-tone={mark}/>}
      </span>
    </button>
    {expanded && <aside className="float-hover" {...dock} aria-label="任务和用量"
      style={layout?.card ? rect(layout.card) : { visibility: "hidden" }}>
      <div className="float-hover-card" ref={content}>
        {!available ? <div className="float-empty">{summary}{disconnected && <button type="button" onClick={retry}>重新连接</button>}</div> : <>
          {showUsage && <div className="float-metrics">
            <div title={preferences?.scope === "local" ? "本机" : "全部设备"}>今日 Token<strong>{usage.tokens}</strong></div>
            {metric("week", "每周剩余")}{metric("fiveHour", "5 小时剩余")}
          </div>}
          {waiting.length > 0 && <div className="float-tasks" data-waiting="">
            {waiting.map(row => <Task key={row.key} row={row} open={open}/>)}
          </div>}
          {running.length > 0 && <section className="float-running">
            <h2><i className="float-dot"/>进行中 {running.length}</h2>
            <div className="float-tasks">{running.map(row => <Task key={row.key} row={row} open={open}/>)}</div>
          </section>}
          {unread.length > 0 && <button type="button" className="float-results" onClick={() => open(unread[0]!.key)}>
            <i className="float-dot"/>{unread.length} 未读<span>{unread[0]!.title}</span><ChevronRight size={14}/>
          </button>}
          {!showUsage && !activity && <div className="float-empty">暂无进行中的任务</div>}
        </>}
      </div>
    </aside>}
  </>;
}
