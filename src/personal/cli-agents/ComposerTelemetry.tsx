// Inline composer telemetry pills (5h quota, TPS with hover TTFT card, cache hit rate)
// and the upgraded Context & Quota popover with the interactive 3D liquid "实体试管".
import { useEffect, useMemo, useState } from "react";
import { ArrowUpRight } from "lucide-react";
import type { CliContextUsage } from "../../../shared/cli-agents";
import { formatCompactTokens } from "../../lib/token-count";
import {
  formatTpsNumber,
  formatTtft,
  readTestTubeEnabled,
  writeTestTubeEnabled,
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
  if (win.pace === "exhaust" || win.remainingPercent <= 5) return "exhaust";
  if (win.pace === "tight" || win.remainingPercent <= 25) return "tight";
  return "ok";
}

export function ComposerTelemetryPills({ telemetry, panelOpen, onTogglePanel, onPulse }: ComposerTelemetryPillsProps) {
  const [tpsHover, setTpsHover] = useState(false);
  const [burstPill, setBurstPill] = useState<"quota" | "tps" | "cache" | null>(null);

  if (!telemetry) return null;

  const displayTps = telemetry.avgTps ?? telemetry.recentTps;
  const hasFiveHour = Boolean(telemetry.fiveHour);
  const hasTps = displayTps !== null;
  const hasCache = telemetry.cacheHitRate !== null;

  if (!hasFiveHour && !hasTps && !hasCache) return null;

  const triggerPill = (kind: "quota" | "tps" | "cache") => {
    setBurstPill(kind);
    onPulse?.();
    onTogglePanel();
    setTimeout(() => setBurstPill((cur) => (cur === kind ? null : cur)), 460);
  };

  return (
    <span className="na-tel-pills">
      {hasFiveHour && telemetry.fiveHour ? (
        <button
          type="button"
          className={`na-tel-pill${burstPill === "quota" ? " is-burst" : ""}`}
          data-panel-trigger="context"
          data-tone={quotaTone(telemetry.fiveHour)}
          aria-expanded={panelOpen}
          title={`5h 配额剩余 ${telemetry.fiveHour.remainingPercent}%${telemetry.fiveHour.resetsIn ? ` · ${telemetry.fiveHour.resetsIn} 后重置` : ""}`}
          onClick={() => triggerPill("quota")}
        >
          <span className="na-tel-k">5h</span>
          <strong>{telemetry.fiveHour.remainingPercent}%</strong>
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
              <div className="na-tps-tip-title">吞吐速率</div>
              <div className="na-tps-tip-row">
                <span>首字延迟</span>
                <strong>{formatTtft(telemetry.ttftMs)}</strong>
              </div>
              <div className="na-tps-tip-row">
                <span>最近速率</span>
                <strong>{telemetry.recentTps !== null ? `${formatTpsNumber(telemetry.recentTps)} tok/s` : "--"}</strong>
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
  modelName?: string;
  telemetry?: ComposerTelemetryData;
  onOpenStats?(): void;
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
  const share = Math.min(1, usage.used / usage.window);
  return share >= 0.9 ? "full" : share >= 0.7 ? "high" : "low";
}

export function ContextTelemetryPopover({ usage, modelName, telemetry, onOpenStats }: ContextTelemetryPopoverProps) {
  const [tubeOn, setTubeOn] = useState<boolean>(readTestTubeEnabled);
  const [providerId, setProviderId] = useState<string>(telemetry?.preferredProviderId ?? telemetry?.providers[0]?.id ?? "");

  useEffect(() => {
    if (!telemetry?.providers.length) return;
    if (!telemetry.providers.some((p) => p.id === providerId)) {
      setProviderId(telemetry.preferredProviderId ?? telemetry.providers[0].id);
    }
  }, [telemetry?.providers, telemetry?.preferredProviderId, providerId]);

  const toggleTube = () => {
    setTubeOn((prev) => {
      const next = !prev;
      writeTestTubeEnabled(next);
      return next;
    });
  };

  const share = usage?.window ? Math.min(1, usage.used / usage.window) : null;
  const pct = share !== null ? Math.round(share * 100) : 0;
  const remainingPct = Math.max(0, 100 - pct);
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

  const tubeSpeed = telemetry?.recentTps ?? telemetry?.avgTps ?? null;
  const hasTelemetryDetails = Boolean(
    modelName ||
      telemetry?.fiveHour ||
      telemetry?.weekly ||
      telemetry?.avgTps !== null ||
      telemetry?.recentTps !== null ||
      telemetry?.ttftMs !== null ||
      telemetry?.cacheHitRate !== null ||
      (telemetry?.providers.length ?? 0) > 0,
  );

  // Preserve exact `.na-context-detail` first `strong` (`78%`) and first `small` (`已用 ... tokens` / `暂无记录`) contracts.
  return (
    <div className="na-context-detail na-ctx-card" data-level={level} data-tube={tubeOn ? "1" : "0"}>
      {tubeOn ? (
        <div className="na-tube-col" aria-hidden="true">
          <div className="na-tube-head">
            <span className="na-tube-tag">CTX</span>
            <span className="na-tube-pct">{share === null ? "--" : `${pct}%`}</span>
          </div>
          <div className="na-tube-stage">
            <div className="na-tube-glass">
              <div className="na-tube-liquid" style={{ height: `${share === null ? 6 : Math.max(8, pct)}%` }}>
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
          <span className="na-tube-foot">
            {tubeSpeed !== null ? `${formatTpsNumber(tubeSpeed)} tok/s` : usage ? formatCompactTokens(usage.used) : "--"}
          </span>
        </div>
      ) : null}

      <div className="na-ctx-main">
        <div className="na-ctx-top">
          <b>上下文窗口</b>
          <button
            type="button"
            className="na-tube-toggle"
            aria-pressed={tubeOn}
            onClick={toggleTube}
          >
            <i className="na-tube-dot" aria-hidden="true" />
            <span>实体试管</span>
          </button>
        </div>

        {usage ? (
          <>
            <div className="na-context-head na-ctx-hero">
              {share !== null ? (
                <span className="na-ctx-hero-line">
                  <strong>{pct}%</strong>
                  <span className="na-ctx-hero-rest"> 已用 · {remainingPct}% 剩余</span>
                </span>
              ) : (
                <strong>{formatCompactTokens(usage.used)}</strong>
              )}
            </div>
            <small className="na-ctx-sub">
              {share === null
                ? `已用 ${formatCompactTokens(usage.used)} tokens`
                : `已用 ${formatCompactTokens(usage.used)} / ${formatCompactTokens(usage.window!)} tokens`}
            </small>
            {share !== null ? (
              <div className="na-context-bar na-ctx-bar">
                <span style={{ width: `${Math.max(2, share * 100)}%` }} />
              </div>
            ) : null}
          </>
        ) : (
          <small role="status" className="na-ctx-empty">暂无记录</small>
        )}

        {telemetry && (telemetry.ttftMs !== null || tubeSpeed !== null) ? (
          <div className="na-ctx-strip">
            <span>
              {telemetry.ttftMs !== null ? `TTFT ${formatTtft(telemetry.ttftMs)}` : "TTFT --"}
              {" · "}
              {tubeSpeed !== null ? `TPS ${formatTpsNumber(tubeSpeed)} tok/s` : "TPS --"}
            </span>
            {usage?.window ? (
              <span>{formatCompactTokens(usage.used)} / {formatCompactTokens(usage.window)}</span>
            ) : null}
          </div>
        ) : null}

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
                <span>5h 配额</span>
                <span className="na-ctx-val">
                  {telemetry.fiveHour.remainingPercent}%
                  {telemetry.fiveHour.resetsIn ? ` · ${telemetry.fiveHour.resetsIn}` : ""}
                </span>
              </div>
            ) : null}
            {telemetry?.weekly ? (
              <div className="na-ctx-row">
                <span>周配额</span>
                <span className="na-ctx-val">
                  {telemetry.weekly.remainingPercent}%
                  {telemetry.weekly.resetsIn ? ` · ${telemetry.weekly.resetsIn}` : ""}
                </span>
              </div>
            ) : null}
            {telemetry && (telemetry.avgTps !== null || telemetry.ttftMs !== null) ? (
              <div className="na-ctx-row">
                <span>吞吐速率</span>
                <span className="na-ctx-val">
                  {telemetry.avgTps !== null ? `${formatTpsNumber(telemetry.avgTps)} tok/s` : "--"}
                  {telemetry.ttftMs !== null ? ` · TTFT ${formatTtft(telemetry.ttftMs)}` : ""}
                </span>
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
                      onClick={() => setProviderId(provider.id)}
                    >
                      {provider.label}
                    </button>
                  ))}
                </div>
              ) : null}
            </div>
            <div className="na-ctx-quota-bars">
              {activeProvider.windows.slice(0, 3).map((win) => (
                <div key={win.label} className="na-ctx-qbar-row">
                  <span className="na-ctx-qbar-label">{win.label}</span>
                  <div className="na-ctx-qbar-track">
                    <span
                      className="na-ctx-qbar-fill"
                      data-tone={quotaTone(win)}
                      style={{ width: `${Math.max(4, win.remainingPercent)}%` }}
                    />
                  </div>
                  <span className="na-ctx-qbar-val">
                    {win.remainingPercent}%{win.resetsIn ? ` · ${win.resetsIn}` : ""}
                  </span>
                </div>
              ))}
            </div>
          </div>
        ) : null}

        {onOpenStats ? (
          <div className="na-ctx-footer">
            <button type="button" className="na-ctx-stats-link" onClick={onOpenStats}>
              <span>完整用量统计</span>
              <ArrowUpRight size={13} aria-hidden="true" />
            </button>
          </div>
        ) : null}
      </div>
    </div>
  );
}
