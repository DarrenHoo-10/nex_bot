// Inline composer telemetry pills (quota, TPS with hover TTFT card, cache hit rate)
// and the Context & Telemetry popover with the 3D liquid test tube.
import { useEffect, useMemo, useState } from "react";
import type { CliContextUsage } from "../../../shared/cli-agents";
import { formatCompactTokens } from "../../lib/token-count";
import {
  formatTpsNumber,
  formatTtft,
  type ComposerTelemetryData,
  type QuotaWindowSummary,
} from "./composer-telemetry";

export interface ComposerTelemetryPillsProps {
  telemetry?: ComposerTelemetryData;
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

export function ComposerTelemetryPills({ telemetry, panelOpen, onTogglePanel, onPulse }: ComposerTelemetryPillsProps) {
  const [tpsHover, setTpsHover] = useState(false);
  const [burstPill, setBurstPill] = useState<"quota" | "tps" | "cache" | null>(null);

  if (!telemetry) return null;

  const displayTps = telemetry.liveTps;
  const quota = telemetry.fiveHour ?? telemetry.weekly;
  const quotaLabel = telemetry.fiveHour ? "5h 剩余" : "周窗口剩余";
  const hasTps = displayTps !== null;
  const hasCache = telemetry.cacheHitRate !== null;

  if (!quota && !hasTps && !hasCache) return null;

  const triggerPill = (kind: "quota" | "tps" | "cache") => {
    setBurstPill(kind);
    onPulse?.();
    onTogglePanel();
    setTimeout(() => setBurstPill((cur) => (cur === kind ? null : cur)), 460);
  };

  return (
    <span className="na-tel-pills">
      {quota ? (
        <button
          type="button"
          className={`na-tel-pill${burstPill === "quota" ? " is-burst" : ""}`}
          data-panel-trigger="context"
          data-tone={quotaTone(quota)}
          aria-expanded={panelOpen}
          title={`${quota.label} · 剩余 ${quota.remainingPercent}%${quota.resetsIn ? ` · ${quota.resetsIn} 后重置` : ""}`}
          onClick={() => triggerPill("quota")}
        >
          <span className="na-tel-k">{quotaLabel}</span>
          <strong>{quota.remainingPercent}%</strong>
        </button>
      ) : null}

      {hasTps && displayTps !== null ? (
        <span
          className="na-tps-wrap"
          onMouseEnter={() => setTpsHover(true)}
          onMouseLeave={() => setTpsHover(false)}
        >
          <button
            type="button"
            className={`na-tel-pill na-tel-tps${burstPill === "tps" ? " is-burst" : ""}`}
            data-panel-trigger="context"
            aria-expanded={panelOpen}
            onFocus={() => setTpsHover(true)}
            onBlur={() => setTpsHover(false)}
            onClick={() => triggerPill("tps")}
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

export function ContextTelemetryPopover({ usage, heading = "上下文窗口", modelName, telemetry, onCompact, compactOutstanding }: ContextTelemetryPopoverProps) {
  const [providerId, setProviderId] = useState<string>(telemetry?.preferredProviderId ?? telemetry?.providers[0]?.id ?? "");
  const [hoveredWindow, setHoveredWindow] = useState<string | null>(null);

  useEffect(() => {
    if (!telemetry?.providers.length) return;
    if (!telemetry.providers.some((p) => p.id === providerId)) {
      setProviderId(telemetry.preferredProviderId ?? telemetry.providers[0].id);
    }
  }, [telemetry?.providers, telemetry?.preferredProviderId, providerId]);

  const share = usage?.window ? usage.used / usage.window : null;
  const pct = (share ?? 0) * 100;
  const fillPct = Math.min(100, pct);
  const percentText = `${Math.round(pct)}%`;
  const level = contextLevel(usage);

  const activeProvider = useMemo(() => {
    if (!telemetry?.providers.length) return undefined;
    return telemetry.providers.find((p) => p.id === providerId) ?? telemetry.providers[0];
  }, [telemetry?.providers, providerId]);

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
      telemetry?.fiveHour ||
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
            {telemetry?.fiveHour ? (
              <div className="na-ctx-row">
                <span>5h 剩余{telemetry.fiveHour.scope && ` · ${telemetry.fiveHour.scope}`}</span>
                <span className="na-ctx-val">
                  {telemetry.fiveHour.remainingPercent}%
                  {telemetry.fiveHour.resetsIn ? ` · ${telemetry.fiveHour.resetsIn}` : ""}
                </span>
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

        {activeProvider ? (
          <div className="na-ctx-quota-box">
            <div className="na-ctx-quota-head">
              <span className="na-ctx-provider-title">
                <b>{activeProvider.label}</b>
                <span className="na-ctx-pace" data-tone={activeProvider.statusTone}>{activeProvider.statusLabel}</span>
              </span>
              {telemetry && telemetry.providers.length > 1 ? (
                <div className="na-ctx-provider-tabs" role="tablist" aria-label="配额提供方">
                  {telemetry.providers.map((provider) => (
                    <button
                      key={provider.id}
                      type="button"
                      role="tab"
                      aria-selected={provider.id === activeProvider.id}
                      onClick={() => {
                        setHoveredWindow(null);
                        setProviderId(provider.id);
                      }}
                    >
                      {provider.label}
                    </button>
                  ))}
                </div>
              ) : null}
            </div>
            <div className="na-ctx-quota-bars">
              {activeProvider.windows.map((win) => {
                const hasReset = Boolean(win.resetsIn);
                const showReset = hasReset && hoveredWindow === win.label;
                return (
                  <div
                    key={win.label}
                    className={`na-ctx-qbar-row${hasReset ? " has-reset" : ""}`}
                    tabIndex={hasReset ? 0 : undefined}
                    onMouseEnter={hasReset ? () => setHoveredWindow(win.label) : undefined}
                    onMouseLeave={hasReset ? () => setHoveredWindow((cur) => (cur === win.label ? null : cur)) : undefined}
                    onFocus={hasReset ? () => setHoveredWindow(win.label) : undefined}
                    onBlur={hasReset ? () => setHoveredWindow((cur) => (cur === win.label ? null : cur)) : undefined}
                  >
                    <span className="na-ctx-qbar-label">{win.label}</span>
                    <span className="na-ctx-qbar-val">剩余 {win.remainingPercent}%</span>
                    <div className="na-ctx-qbar-track">
                      <span
                        className="na-ctx-qbar-fill"
                        data-tone={quotaTone(win)}
                        style={{ width: `${Math.max(0, Math.min(100, win.remainingPercent))}%` }}
                      />
                    </div>
                    {showReset ? (
                      <div className="na-qbar-tip" role="tooltip">
                        {win.resetsIn} 后重置
                      </div>
                    ) : null}
                  </div>
                );
              })}
            </div>
          </div>
        ) : null}
      </div>
    </div>
  );
}
