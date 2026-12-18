// Inline composer telemetry pills (quota, TPS with hover TTFT card, cache hit rate)
// and the Context & Telemetry popover with the 3D liquid test tube.
import { useEffect, useId, useMemo, useRef, useState } from "react";
import { Check, ChevronDown, RefreshCw } from "lucide-react";
import { HarnessMark } from "./tokendance/HarnessMark";
import { formatQuotaTime, quotaAlias } from "./quota-display";
import type { CliContextUsage } from "../../../shared/cli-agents";
import { formatCompactTokens } from "../../lib/token-count";
import {
  formatTpsNumber,
  formatTtft,
  selectedQuota,
  type QuotaAccountSummary,
  type ComposerTelemetryData,
  type QuotaWindowSummary,
} from "./composer-telemetry";

const canHover = () => !window.matchMedia?.("(any-hover: none)").matches;

export interface ComposerTelemetryPillsProps {
  telemetry?: ComposerTelemetryData;
  selectedQuotaId?: string;
  panelOpen: boolean;
  onTogglePanel(): void;
  onPulse?(): void;
}

function quotaTone(win?: QuotaWindowSummary): "ok" | "tight" | "exhaust" {
  if (!win) return "ok";
  if (win.remainingPercent <= 5) return "exhaust";
  if (win.remainingPercent <= 25) return "tight";
  return "ok";
}

export function ComposerTelemetryPills({ telemetry, selectedQuotaId, panelOpen, onTogglePanel, onPulse }: ComposerTelemetryPillsProps) {
  const [tpsHover, setTpsHover] = useState(false);
  const [burstPill, setBurstPill] = useState<"quota" | "tps" | "cache" | null>(null);

  if (!telemetry) return null;

  const displayTps = telemetry.liveTps;
  const account = selectedQuota(telemetry, selectedQuotaId);
  const sameTool = telemetry.accounts.filter(item => item.harnessId === account?.harnessId);
  const localMatch = account?.onDevice && account.id === telemetry.preferredAccountId && sameTool.filter(item => item.onDevice).length === 1;
  const chosen = account && (account.id === selectedQuotaId || localMatch);
  const quota = chosen ? previewWindow(account) : undefined;
  const quotaLabel = chosen ? (sameTool.length > 1 ? quotaName(account, true) || account.sources || account.label : account.label)
    : telemetry.accounts.length ? "额度" : "";
  const quotaValue = chosen ? quotaPreview(account) : telemetry.accounts.length ? telemetry.accounts.length + " 个账号"
    : telemetry.quotaMessage;
  const hasTps = displayTps !== null;
  const hasCache = telemetry.cacheHitRate !== null;
  if (!quotaValue && !hasTps && !hasCache) return null;

  const triggerPill = (kind: "quota" | "tps" | "cache") => {
    setBurstPill(kind);
    onPulse?.();
    onTogglePanel();
    setTimeout(() => setBurstPill((cur) => (cur === kind ? null : cur)), 460);
  };

  return (
    <span className="na-tel-pills">
      {quotaValue && <button type="button" className={`na-tel-pill na-tel-quota${burstPill === "quota" ? " is-burst" : ""}`}
        data-panel-trigger="context" data-tone={chosen ? account.statusTone : "idle"} aria-expanded={panelOpen}
        title={chosen ? [quotaTitle(account), quotaDetails(account), quota?.resetsIn && quota.resetsIn + " 后重置"].filter(Boolean).join(" · ") : "查看账号额度"}
        onClick={() => triggerPill("quota")}>
        {chosen && sameTool.length > 1 && <HarnessMark agentId={account.harnessId} size="sm"/>}
        {quotaLabel && <span className="na-tel-k">{quotaLabel}</span>}
        <strong>{quotaValue}</strong>
        <ChevronDown size={12} aria-hidden="true"/>
      </button>}

      {hasTps && displayTps !== null ? (
        <span
          className="na-tps-wrap"
          onPointerEnter={(e) => { if (e.pointerType === "mouse" && canHover()) setTpsHover(true); }}
          onPointerLeave={() => setTpsHover(false)}
        >
          <button
            type="button"
            className={`na-tel-pill na-tel-tps${burstPill === "tps" ? " is-burst" : ""}`}
            data-panel-trigger="context"
            aria-expanded={panelOpen}
            onFocus={(e) => { if (canHover() && e.currentTarget.matches(":focus-visible")) setTpsHover(true); }}
            onBlur={() => setTpsHover(false)}
            onClick={() => { setTpsHover(false); triggerPill("tps"); }}
          >
            <strong>{formatTpsNumber(displayTps)}</strong>
            <span className="na-tel-k">tok/s</span>
          </button>
          {tpsHover && !panelOpen ? (
            <div className="na-tps-tip" role="tooltip">
              <div className="na-tps-tip-row">
                <span>TPS</span>
                <strong>{formatTpsNumber(displayTps)} tok/s</strong>
              </div>
              <div className="na-tps-tip-row">
                <span>TTFT</span>
                <strong>{formatTtft(telemetry.ttftMs)}</strong>
              </div>
            </div>
          ) : null}
        </span>
      ) : null}

      {hasCache && telemetry.cacheHitRate !== null ? (
        <button
          type="button"
          className={`na-tel-pill na-tel-cache${burstPill === "cache" ? " is-burst" : ""}`}
          data-panel-trigger="context"
          aria-expanded={panelOpen}
          title={`提示词缓存命中率 ${telemetry.cacheHitRate.toFixed(1)}%`}
          onClick={() => triggerPill("cache")}
        >
          <span className="na-tel-k">缓存</span>
          <strong>{telemetry.cacheHitRate.toFixed(1)}%</strong>
        </button>
      ) : null}
    </span>
  );
}

export interface ContextTelemetryPopoverProps {
  usage: CliContextUsage | undefined;
  heading?: string;
  selectedQuotaId?: string;
  onSelectQuota?(id: string): void;
  modelName?: string;
  telemetry?: ComposerTelemetryData;
  onCompact?(): void;
  compactOutstanding?: boolean;
}

function formatTick(tokens: number): string {
  if (tokens >= 1_000_000) {
    const m = tokens / 1_000_000;
    return `${Number.isInteger(m) ? m : m.toFixed(1)}M`;
  }
  return `${Math.round(tokens / 1000)}k`;
}

function contextLevel(usage: CliContextUsage | undefined): "none" | "low" | "high" | "full" {
  if (!usage?.window) return "none";
  const share = usage.used / usage.window;
  return share >= 0.9 ? "full" : share >= 0.7 ? "high" : "low";
}

function quotaName(account: QuotaAccountSummary, compact = false) {
  const id = account.accountId;
  return id ? quotaAlias(id) || (compact ? "" : "账号 ") + id.slice(0, 8).toUpperCase() : "";
}

function quotaDetails(account: QuotaAccountSummary) {
  const id = account.accountId;
  const code = id && quotaAlias(id) ? id.slice(0, 8).toUpperCase() : "";
  return [account.plan, account.sources, code, !id && account.windows.length ? "待识别账号" : ""].filter(Boolean).join(" · ");
}

function quotaTitle(account: QuotaAccountSummary) {
  return [account.label, quotaName(account)].filter(Boolean).join(" · ");
}

function previewWindow(account: QuotaAccountSummary) {
  return account.fiveHour ?? account.weekly ?? (account.windows.length === 1 ? account.windows[0] : undefined);
}

function quotaPreview(account: QuotaAccountSummary) {
  const win = previewWindow(account);
  if (!win) return account.windows.length ? account.windows.length + " 个窗口" : account.statusLabel;
  const period = win.windowMinutes === 300 ? "5h " : win.windowMinutes === 10080 ? "周 " : win.windowMinutes === 1440 ? "日 " : "剩余 ";
  return period + win.remainingPercent + "%";
}

function AccountLabel({ account }: { account: QuotaAccountSummary }) {
  const name = quotaTitle(account);
  const details = quotaDetails(account);
  return <>
    <HarnessMark agentId={account.harnessId} size="sm"/>
    <span className="na-quota-caption">
      <span title={name}>{name}</span>
      {details && <span title={details}>{details}</span>}
    </span>
  </>;
}

function QuotaPicker({ accounts, account, choose }: {
  accounts: QuotaAccountSummary[]; account: QuotaAccountSummary; choose(id: string): void;
}) {
  const listId = useId();
  const trigger = useRef<HTMLButtonElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const [highlight, setHighlight] = useState<string>();
  const expanded = highlight !== undefined;
  const selected = accounts.indexOf(account);
  const hovered = accounts.findIndex(a => a.id === highlight);
  const index = hovered < 0 ? selected : hovered;
  useEffect(() => {
    if (expanded) list.current?.children[index]?.scrollIntoView?.({ block: "nearest" });
  }, [expanded, index]);
  const close = () => setHighlight(undefined);
  const pick = (id: string) => {
    choose(id);
    close();
    trigger.current?.focus({ preventScroll: true });
  };
  return <div className="na-quota-picker" onBlur={event => {
    if (!event.currentTarget.contains(event.relatedTarget)) close();
  }}>
    <button ref={trigger} type="button" role="combobox" className="na-quota-choice" aria-label={"选择额度账号，当前 " + quotaTitle(account)}
      aria-haspopup="listbox" aria-expanded={expanded} aria-controls={expanded ? listId : undefined}
      aria-activedescendant={expanded ? listId + "-" + index : undefined}
      onClick={event => {
        event.currentTarget.focus({ preventScroll: true });
        setHighlight(expanded ? undefined : account.id);
      }}
      onKeyDown={event => {
        if (event.key === "Tab") { close(); return; }
        if (event.key === "Escape" && expanded) close();
        else if (event.key === "Enter" || event.key === " ") {
          if (expanded) pick(accounts[index]!.id);
          else setHighlight(account.id);
        } else if (event.key === "ArrowDown" || event.key === "ArrowUp" || event.key === "Home" || event.key === "End") {
          const next = event.key === "Home" ? 0 : event.key === "End" ? accounts.length - 1 :
            expanded ? (index + (event.key === "ArrowDown" ? 1 : -1) + accounts.length) % accounts.length : selected;
          setHighlight(accounts[next]!.id);
        } else return;
        event.preventDefault();
        event.stopPropagation();
      }}>
      <AccountLabel account={account}/>
      <ChevronDown size={15} aria-hidden="true"/>
    </button>
    {expanded && <div className="na-quota-options" id={listId} role="listbox" aria-label="额度账号" ref={list}>
      {accounts.map((item, i) => <button key={item.id} id={listId + "-" + i} type="button" role="option" tabIndex={-1}
        aria-selected={item.id === account.id} data-active={i === index} className="na-quota-choice"
        onMouseDown={event => event.preventDefault()} onClick={() => pick(item.id)}>
        <AccountLabel account={item}/>
        <span className="na-quota-option-value" data-tone={item.statusTone}>{quotaPreview(item)}</span>
        {item.id === account.id && <Check size={15} aria-hidden="true"/>}
      </button>)}
    </div>}
  </div>;
}

function QuotaWindowRow({ win }: { win: QuotaWindowSummary }) {
  const [preview, setPreview] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const touched = useRef(false);
  const bar = <>
    <span className="na-ctx-qbar-label">{win.label}</span>
    <span className="na-ctx-qbar-val">剩余 {win.remainingPercent}%</span>
    <span className="na-ctx-qbar-track">
      <span className="na-ctx-qbar-fill" data-tone={quotaTone(win)}
        style={{ width: `${Math.max(0, Math.min(100, win.remainingPercent))}%` }}/>
    </span>
  </>;
  if (!win.resetsIn) return <div className="na-ctx-qbar-row">{bar}</div>;
  return <button type="button" className="na-ctx-qbar-row has-reset" aria-expanded={expanded}
    onPointerEnter={e => { if (e.pointerType === "mouse") touched.current = false; }}
    onPointerDown={e => { touched.current = e.pointerType !== "mouse"; if (touched.current) setPreview(false); }}
    onMouseEnter={() => { if (canHover() && !touched.current) setPreview(true); }} onMouseLeave={() => setPreview(false)}
    onFocus={e => { if (canHover() && !touched.current && e.currentTarget.matches(":focus-visible")) setPreview(true); }}
    onBlur={() => { touched.current = false; setPreview(false); }}
    onClick={() => { setPreview(false); setExpanded(value => !value); }}>
    {bar}
    {expanded ? <span className="na-ctx-qbar-reset">{win.resetsIn} 后重置</span>
      : preview && <span className="na-qbar-tip" role="tooltip">{win.resetsIn} 后重置</span>}
  </button>;
}

function QuotaDetails({ account, telemetry, choose }: {
  account?: QuotaAccountSummary; telemetry?: ComposerTelemetryData; choose(id: string): void;
}) {
  if (!account && !telemetry?.quotaMessage) return null;
  const stamp = account && formatQuotaTime(account.sampledAt);
  const refreshing = telemetry?.refreshing;
  const refreshLabel = refreshing ? "正在刷新额度" : "刷新额度";
  return <div className="na-ctx-quota-box">
    <div className="na-ctx-quota-head">
      <b>账号额度</b>
      <span className="na-ctx-pace" role="status" data-tone={refreshing ? "idle" : telemetry?.quotaMessage ? "tight" : account?.statusTone}>
        {refreshing ? "正在刷新" : telemetry?.quotaMessage ?? account?.statusLabel}
      </span>
      {account && stamp && <time className="na-ctx-quota-time" dateTime={new Date(account.sampledAt).toISOString()}
        aria-label={"采样于 " + stamp}><span>采样于 </span>{stamp}</time>}
      {telemetry?.refreshQuotas && <button type="button" aria-label={refreshLabel} title={refreshLabel}
        className="na-quota-refresh" disabled={refreshing} onClick={telemetry.refreshQuotas}>
        <RefreshCw size={14} className={refreshing ? "na-busy-icon" : undefined} aria-hidden="true"/>
      </button>}
    </div>
    {account && telemetry && (telemetry.accounts.length > 1
      ? <QuotaPicker accounts={telemetry.accounts} account={account} choose={choose}/>
      : <div className="na-quota-choice"><AccountLabel account={account}/></div>)}
    {!!account?.windows.length && <div key={account.id} className="na-ctx-quota-bars">
      {account.windows.map(win => <QuotaWindowRow key={win.label} win={win}/>)}
    </div>}
  </div>;
}

export function ContextTelemetryPopover({ usage, heading = "上下文窗口", modelName, telemetry, selectedQuotaId, onSelectQuota, onCompact, compactOutstanding }: ContextTelemetryPopoverProps) {
  const [selection, setSelection] = useState<string>();
  const account = selectedQuota(telemetry, onSelectQuota ? selectedQuotaId : selection);
  const share = usage?.window ? usage.used / usage.window : null;
  const pct = (share ?? 0) * 100;
  const fillPct = Math.min(100, pct);
  const percentText = `${Math.round(pct)}%`;
  const level = contextLevel(usage);

  const ticks = useMemo(() => {
    if (usage?.window && usage.window >= 8000) {
      return [
        { pct: 75, label: formatTick(usage.window * 0.75) },
        { pct: 50, label: formatTick(usage.window * 0.5) },
        { pct: 25, label: formatTick(usage.window * 0.25) },
      ];
    }
    return [
      { pct: 75, label: "75%" },
      { pct: 50, label: "50%" },
      { pct: 25, label: "25%" },
    ];
  }, [usage?.window]);

  const displayTps = telemetry?.liveTps ?? null;
  const hasTelemetryDetails = Boolean(
    modelName ||
      displayTps !== null ||
      (telemetry?.ttftMs !== null && telemetry?.ttftMs !== undefined) ||
      (telemetry?.cacheHitRate !== null && telemetry?.cacheHitRate !== undefined),
  );

  // Preserve exact `.na-context-detail` first `strong` (`78%`) and first `small` (`已用 ... tokens` / `暂无记录`) contracts.
  return (
    <div className="na-context-detail na-ctx-card" data-level={level}>
      <div className="na-tube-col" aria-hidden="true">
        <div className="na-tube-head">
          <span className="na-tube-tag">CTX</span>
          <span className="na-tube-pct">{share === null ? "--" : percentText}</span>
        </div>
        <div className="na-tube-stage">
          <div className="na-tube-glass">
            <div className="na-tube-liquid" style={{ height: `${share === null ? 6 : Math.max(8, fillPct)}%` }}>
              <span className="na-tube-meniscus" />
              <span className="na-tube-bubble na-tb-1" />
              <span className="na-tube-bubble na-tb-2" />
              <span className="na-tube-bubble na-tb-3" />
            </div>
            <span className="na-tube-glare" />
          </div>
          <div className="na-tube-ticks">
            {ticks.map((tick) => (
              <span key={tick.pct} className="na-tube-tick" style={{ bottom: `${tick.pct}%` }}>
                <i>—</i>
                {tick.label}
              </span>
            ))}
          </div>
        </div>
        {displayTps !== null && <span className="na-tube-foot">{formatTpsNumber(displayTps)} tok/s</span>}
      </div>

      <div className="na-ctx-main">
        <div className="na-ctx-top">
          <b>{heading}</b>
          {usage ? (
            <strong>{share !== null ? percentText : formatCompactTokens(usage.used)}</strong>
          ) : null}
        </div>

        {share !== null && <div className="na-context-bar na-ctx-bar">
          <span style={{ width: `${Math.max(2, fillPct)}%` }} />
        </div>}
        <div className="na-ctx-usage">
          {usage ? (
            <small className="na-ctx-sub">
              {share === null
                ? `已用 ${formatCompactTokens(usage.used)} tokens`
                : `已用 ${formatCompactTokens(usage.used)} / ${formatCompactTokens(usage.window!)} tokens`}
            </small>
          ) : <small role="status" className="na-ctx-empty">暂无记录</small>}
          {onCompact && <button type="button" className="na-ctx-compact" aria-label="压缩上下文" disabled={compactOutstanding} onClick={onCompact}>压缩</button>}
        </div>

        {hasTelemetryDetails ? (
          <div className="na-ctx-rows">
            {modelName ? (
              <div className="na-ctx-row">
                <span>当前模型</span>
                <span className="na-ctx-val">{modelName}</span>
              </div>
            ) : null}
            {displayTps !== null ? (
              <div className="na-ctx-row">
                <span>TPS</span>
                <span className="na-ctx-val">{formatTpsNumber(displayTps)} tok/s</span>
              </div>
            ) : null}
            {telemetry && telemetry.ttftMs !== null ? (
              <div className="na-ctx-row">
                <span>TTFT</span>
                <span className="na-ctx-val">{formatTtft(telemetry.ttftMs)}</span>
              </div>
            ) : null}
            {telemetry && telemetry.cacheHitRate !== null ? (
              <div className="na-ctx-row">
                <span>缓存</span>
                <span className="na-ctx-val">{telemetry.cacheHitRate.toFixed(1)}%</span>
              </div>
            ) : null}
          </div>
        ) : null}

      </div>
      <QuotaDetails account={account} telemetry={telemetry} choose={onSelectQuota ?? setSelection}/>
    </div>
  );
}
