// Live composer telemetry: combines TokenDance quota/overview snapshots with
// real-time per-session streaming TTFT and recent output TPS.
import { useCallback, useEffect, useRef, useState } from "react";
import type { CliEngine, CliItem, CliSessionKey, CliSessionState, CliSessionTelemetry } from "../../../shared/cli-agents";
import type {
  CliStatsOverviewResponse,
  CliStatsQuotaPace,
  CliStatsQuotaWindow,
  CliStatsQuotasResponse,
} from "../../../shared/cli-stats";
import { fetchStatsOverview, fetchStatsQuotas } from "./api";

export const NEXAGENT_COMPANIONS_KEY = "nexagent.companions";

export function readCompanionsEnabled(): boolean {
  try {
    return localStorage.getItem(NEXAGENT_COMPANIONS_KEY) !== "0";
  } catch {
    return true;
  }
}

export function writeCompanionsEnabled(enabled: boolean): void {
  try {
    localStorage.setItem(NEXAGENT_COMPANIONS_KEY, enabled ? "1" : "0");
  } catch {
    // Storage unavailable.
  }
}

export interface QuotaWindowSummary {
  label: string;
  remainingPercent: number;
  usedPercent: number;
  windowMinutes: number;
  resetsIn: string | null;
  pace: CliStatsQuotaPace;
}

export interface QuotaProviderSummary {
  id: string;
  label: string;
  harnessId: string;
  statusLabel: string;
  statusTone: "ok" | "tight" | "exhaust" | "idle";
  fiveHour?: QuotaWindowSummary;
  weekly?: QuotaWindowSummary;
  windows: QuotaWindowSummary[];
}

export interface SessionTurnMetrics {
  ttftMs: number | null;
  recentTps: number | null;
  avgTps: number | null;
  streaming?: boolean;
}

export interface ComposerTelemetryData {
  fiveHour?: QuotaWindowSummary;
  weekly?: QuotaWindowSummary;
  providers: QuotaProviderSummary[];
  preferredProviderId?: string;
  avgTps: number | null;
  recentTps: number | null;
  ttftMs: number | null;
  cacheHitRate: number | null;
}

export interface WorkspaceTelemetryState {
  overview: CliStatsOverviewResponse | null;
  quotas: CliStatsQuotasResponse | null;
  refresh(): void;
}

/** Lightweight token estimator for live streaming velocity (CJK + Latin). */
export function estimateTokens(text: string): number {
  if (!text) return 0;
  let cjk = 0;
  let other = 0;
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i);
    if (
      (code >= 0x4e00 && code <= 0x9fff) ||
      (code >= 0x3400 && code <= 0x4dbf) ||
      (code >= 0x3040 && code <= 0x30ff) ||
      (code >= 0xac00 && code <= 0xd7af)
    ) {
      cjk++;
    } else {
      other++;
    }
  }
  return cjk * 0.68 + other * 0.27;
}

/** Compact countdown matching `4h14m` / `5d8h` / `32m`. */
export function formatResetCountdown(resetsAt?: number, now = Date.now()): string | null {
  if (typeof resetsAt !== "number" || !Number.isFinite(resetsAt) || resetsAt <= 0) return null;
  const targetMs = resetsAt < 1e12 ? resetsAt * 1000 : resetsAt;
  const diffSec = Math.max(0, Math.round((targetMs - now) / 1000));
  if (diffSec < 60) return "<1m";
  const totalMin = Math.floor(diffSec / 60);
  const days = Math.floor(totalMin / 1440);
  const hours = Math.floor((totalMin % 1440) / 60);
  const mins = totalMin % 60;
  if (days > 0) return hours > 0 ? `${days}d${hours}h` : `${days}d`;
  if (hours > 0) return mins > 0 ? `${hours}h${mins}m` : `${hours}h`;
  return `${mins}m`;
}

export function formatTtft(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms) || ms <= 0) return "--";
  if (ms < 1000) return `${Math.round(ms)}ms`;
  return `${(ms / 1000).toFixed(2)}s`;
}

export function formatTpsNumber(tps: number | null | undefined): string {
  if (tps === null || tps === undefined || !Number.isFinite(tps) || tps <= 0) return "--";
  return tps >= 100 ? tps.toFixed(1) : tps.toFixed(1);
}

function normalizeProviderId(harnessId: string, windowProvider?: string): string {
  if (/^(agy|antigravity)$/i.test(harnessId)) return "gemini";
  const raw = (windowProvider || harnessId || "").toLowerCase();
  if (raw.includes("gemini") || raw.includes("antigravity") || raw === "agy") return "gemini";
  if (raw.includes("claude")) return "claude";
  if (raw.includes("codex") || raw.includes("openai") || raw.includes("gpt")) return "codex";
  if (raw.includes("zcode") || raw.includes("glm")) return "zcode";
  return raw || "agent";
}

function providerLabel(id: string): string {
  switch (id) {
    case "gemini": return "Gemini";
    case "claude": return "Claude";
    case "codex": return "Codex";
    case "zcode": return "ZCode";
    default: return id.charAt(0).toUpperCase() + id.slice(1);
  }
}

function engineToProviderId(engine?: CliEngine): string {
  switch (engine) {
    case "agy": return "gemini";
    case "claude": return "claude";
    case "codex": return "codex";
    case "zcode": return "zcode";
    default: return "claude";
  }
}

function isFiveHourWindow(w: CliStatsQuotaWindow): boolean {
  if (w.windowMinutes > 0 && w.windowMinutes <= 420) return true;
  return /5\s*h|session|short|5小时|5h/i.test(w.label);
}

function isWeeklyWindow(w: CliStatsQuotaWindow): boolean {
  if (w.windowMinutes >= 1440) return true;
  return /week|7\s*d|周/i.test(w.label);
}

function friendlyWindowLabel(w: CliStatsQuotaWindow): string {
  if (isFiveHourWindow(w)) return "5h窗口";
  if (isWeeklyWindow(w)) return "周额度";
  return w.label;
}

function paceSummary(windows: readonly QuotaWindowSummary[]): { label: string; tone: "ok" | "tight" | "exhaust" | "idle" } {
  if (windows.some((w) => w.pace === "exhaust" || w.remainingPercent <= 5)) return { label: "紧张", tone: "exhaust" };
  if (windows.some((w) => w.pace === "tight" || w.remainingPercent <= 25)) return { label: "偏紧", tone: "tight" };
  if (windows.some((w) => w.remainingPercent > 0)) return { label: "充裕", tone: "ok" };
  return { label: "空闲", tone: "idle" };
}

export function buildQuotaProviders(
  quotas: CliStatsQuotasResponse | null,
  deviceId?: string,
  now = Date.now(),
): QuotaProviderSummary[] {
  if (!quotas?.configured || !quotas.devices?.length) return [];
  const orderedDevices = deviceId
    ? [...quotas.devices].sort((a, b) => (a.deviceId === deviceId ? -1 : b.deviceId === deviceId ? 1 : 0))
    : quotas.devices;

  const byProvider = new Map<string, { harnessId: string; windows: QuotaWindowSummary[] }>();

  for (const device of orderedDevices) {
    for (const agent of device.agents ?? []) {
      if (!agent.windows?.length || agent.status === "stale" || agent.status === "expired") continue;
      for (const win of agent.windows) {
        const providerId = normalizeProviderId(agent.harnessId, win.provider);
        const existing = byProvider.get(providerId);
        const used = Math.max(0, Math.min(100, Math.round(win.usedPercent)));
        const remaining = Math.max(0, Math.min(100, 100 - used));
        const mapped: QuotaWindowSummary = {
          label: friendlyWindowLabel(win),
          remainingPercent: remaining,
          usedPercent: used,
          windowMinutes: win.windowMinutes,
          resetsIn: formatResetCountdown(win.resetsAt, now),
          pace: win.pace,
        };
        if (!existing) {
          byProvider.set(providerId, { harnessId: agent.harnessId, windows: [mapped] });
        } else if (!existing.windows.some((entry) => entry.label === mapped.label)) {
          existing.windows.push(mapped);
        }
      }
    }
  }

  const result: QuotaProviderSummary[] = [];
  for (const [id, entry] of byProvider.entries()) {
    const fiveHour = entry.windows.find((w) => w.windowMinutes > 0 && w.windowMinutes <= 420)
      ?? entry.windows.find((w) => /5h|5小时/i.test(w.label));
    const weekly = entry.windows.find((w) => w.windowMinutes >= 1440)
      ?? entry.windows.find((w) => /周|week|7d/i.test(w.label));
    const status = paceSummary(entry.windows);
    result.push({
      id,
      label: providerLabel(id),
      harnessId: entry.harnessId,
      statusLabel: status.label,
      statusTone: status.tone,
      fiveHour,
      weekly,
      windows: entry.windows,
    });
  }
  return result;
}

const MIN_TPS = 0.5;
const MAX_TPS = 600;
const MIN_TTFT_MS = 10;
const MAX_TTFT_MS = 120_000;

function sanitizeTps(value: number | null | undefined): number | null {
  if (typeof value !== "number" || !Number.isFinite(value) || value < MIN_TPS || value > MAX_TPS) return null;
  return Math.round(value * 10) / 10;
}

function sanitizeTtft(value: number | null | undefined): number | null {
  if (typeof value !== "number" || !Number.isFinite(value) || value < MIN_TTFT_MS || value > MAX_TTFT_MS) return null;
  return Math.round(value);
}

function medianOf(values: readonly number[]): number | null {
  if (!values.length) return null;
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  const med = sorted.length % 2 === 1 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
  return sanitizeTps(med);
}

/**
 * Historical transcript timestamps only record completed block write times, not decode spans;
 * dividing token counts by cross-block spans causes artificial spikes and tool-call dilution.
 * Kept as a no-op export for compatibility — verified streaming TPS comes from StreamObserver or live in-place deltas.
 */
export function deriveHistoricalTurnMetrics(_items: readonly CliItem[]): SessionTurnMetrics {
  return { ttftMs: null, recentTps: null, avgTps: null, streaming: false };
}

/** Shared workspace-level polling for TokenDance overview (cache hit rate / TPS) and quotas. */
export function useWorkspaceTelemetry(enabled: boolean): WorkspaceTelemetryState {
  const [overview, setOverview] = useState<CliStatsOverviewResponse | null>(null);
  const [quotas, setQuotas] = useState<CliStatsQuotasResponse | null>(null);
  const [tick, setTick] = useState(0);

  const refresh = useCallback(() => {
    setTick((n) => n + 1);
  }, []);

  useEffect(() => {
    if (!enabled) return;
    let alive = true;
    const controller = new AbortController();
    const tzOffsetMinutes = -new Date().getTimezoneOffset();

    const load = async () => {
      try {
        const [todayOv, quotaRes] = await Promise.all([
          fetchStatsOverview({ range: "today", tzOffsetMinutes }, controller.signal).catch(() => null),
          fetchStatsQuotas(undefined, controller.signal).catch(() => null),
        ]);
        if (!alive) return;
        if (quotaRes) setQuotas(quotaRes);

        const hasTodayData = Boolean(
          todayOv?.configured &&
            todayOv.summary &&
            (todayOv.summary.cacheHitRate.value !== null ||
              (todayOv.summary.outputTps.p50 ?? todayOv.summary.outputTps.value) !== null),
        );
        if (hasTodayData && todayOv) {
          setOverview(todayOv);
          return;
        }
        if (todayOv?.configured) {
          const fallbackOv = await fetchStatsOverview({ range: "7d", tzOffsetMinutes }, controller.signal).catch(() => null);
          if (!alive) return;
          setOverview(fallbackOv ?? todayOv);
        }
      } catch {
        // Silent fallback: telemetry never disrupts chat.
      }
    };

    void load();
    const timer = setInterval(() => { void load(); }, 60_000);
    return () => {
      alive = false;
      controller.abort();
      clearInterval(timer);
    };
  }, [enabled, tick]);

  return { overview, quotas, refresh };
}

interface LiveItemStream {
  firstAt: number;
  lastAt: number;
  baselineTokens: number;
  lastTokens: number;
  updates: number;
}

interface LiveTracker {
  sessionKey: CliSessionKey;
  prevState: CliSessionState;
  turnStartedAt: number | null;
  firstTokenAt: number | null;
  knownIds: Set<string>;
  itemStreams: Map<string, LiveItemStream>;
  activeStreamTps: number | null;
  samples: number[];
  ttftMs: number | null;
  recentTps: number | null;
  streaming: boolean;
}

/**
 * Fallback real-time TTFT and in-place streaming TPS tracker for sessions without executor SSE telemetry.
 * Strictly requires >=3 incremental text updates on the SAME item id (excluding single-shot completed JSONL writes)
 * and subtracts baselineTokens so decode velocity is never inflated.
 */
export function useSessionTurnMetrics(
  sessionKey: CliSessionKey,
  state: CliSessionState,
  items: readonly CliItem[],
): { metrics: SessionTurnMetrics; noteSend(): void } {
  const trackerRef = useRef<LiveTracker>({
    sessionKey,
    prevState: state,
    turnStartedAt: null,
    firstTokenAt: null,
    knownIds: new Set(items.map((item) => item.id)),
    itemStreams: new Map(),
    activeStreamTps: null,
    samples: [],
    ttftMs: null,
    recentTps: null,
    streaming: false,
  });
  const [live, setLive] = useState<SessionTurnMetrics>({ ttftMs: null, recentTps: null, avgTps: null, streaming: false });

  // Reset live tracker on session change
  useEffect(() => {
    if (trackerRef.current.sessionKey !== sessionKey) {
      trackerRef.current = {
        sessionKey,
        prevState: state,
        turnStartedAt: null,
        firstTokenAt: null,
        knownIds: new Set(items.map((item) => item.id)),
        itemStreams: new Map(),
        activeStreamTps: null,
        samples: [],
        ttftMs: null,
        recentTps: null,
        streaming: false,
      };
      setLive({ ttftMs: null, recentTps: null, avgTps: null, streaming: false });
    }
  }, [sessionKey, state, items]);

  const noteSend = useCallback(() => {
    const tracker = trackerRef.current;
    tracker.turnStartedAt = Date.now();
    tracker.firstTokenAt = null;
    tracker.knownIds = new Set(items.map((item) => item.id));
    tracker.itemStreams.clear();
    tracker.activeStreamTps = null;
    tracker.streaming = false;
  }, [items]);

  useEffect(() => {
    const tracker = trackerRef.current;
    if (tracker.sessionKey !== sessionKey) return;
    const now = Date.now();

    if (state === "running" && tracker.prevState !== "running" && tracker.turnStartedAt === null) {
      // Live transition from idle/waiting to running observed in real time.
      tracker.turnStartedAt = now;
      tracker.firstTokenAt = null;
      tracker.knownIds = new Set(items.map((item) => item.id));
      tracker.itemStreams.clear();
      tracker.activeStreamTps = null;
      tracker.streaming = false;
    }
    tracker.prevState = state;

    if (state === "running") {
      let activeGrowth = false;
      for (const item of items) {
        if (tracker.knownIds.has(item.id)) continue;
        if (
          tracker.turnStartedAt !== null &&
          tracker.firstTokenAt === null &&
          (item.kind === "assistant" || item.kind === "thinking" || item.kind === "tool")
        ) {
          tracker.firstTokenAt = now;
          const ttft = sanitizeTtft(now - tracker.turnStartedAt);
          if (ttft !== null) tracker.ttftMs = ttft;
        }
        if (item.kind !== "assistant" && item.kind !== "thinking") continue;
        const tokens = estimateTokens(item.text);
        const existing = tracker.itemStreams.get(item.id);
        if (!existing) {
          tracker.itemStreams.set(item.id, {
            firstAt: now,
            lastAt: now,
            baselineTokens: tokens,
            lastTokens: tokens,
            updates: 1,
          });
          continue;
        }
        if (tokens <= existing.lastTokens) continue;
        if (now - existing.lastAt > 3000) {
          // Break segment across >3s pauses (tool calls or network stalls).
          tracker.itemStreams.set(item.id, {
            firstAt: now,
            lastAt: now,
            baselineTokens: existing.lastTokens,
            lastTokens: tokens,
            updates: 1,
          });
          continue;
        }
        existing.updates += 1;
        existing.lastAt = now;
        existing.lastTokens = tokens;
        const deltaTokens = existing.lastTokens - existing.baselineTokens;
        const elapsedSec = (now - existing.firstAt) / 1000;
        if (existing.updates >= 3 && elapsedSec >= 0.4 && deltaTokens >= 8) {
          const speed = sanitizeTps(deltaTokens / elapsedSec);
          if (speed !== null) {
            tracker.recentTps = speed;
            tracker.activeStreamTps = speed;
            activeGrowth = true;
          }
        }
      }
      if (activeGrowth) {
        tracker.streaming = true;
      } else if (tracker.streaming) {
        let recentTouch = false;
        for (const stream of tracker.itemStreams.values()) {
          if (now - stream.lastAt <= 2500) {
            recentTouch = true;
            break;
          }
        }
        if (!recentTouch) tracker.streaming = false;
      }
    } else {
      if (tracker.activeStreamTps !== null) {
        tracker.samples = [...tracker.samples.slice(-24), tracker.activeStreamTps];
        tracker.activeStreamTps = null;
      }
      tracker.turnStartedAt = null;
      tracker.firstTokenAt = null;
      tracker.streaming = false;
      tracker.itemStreams.clear();
      tracker.knownIds = new Set(items.map((item) => item.id));
    }

    const median = medianOf(tracker.samples);
    const next: SessionTurnMetrics = {
      ttftMs: tracker.ttftMs,
      recentTps: tracker.recentTps,
      avgTps: median ?? tracker.recentTps,
      streaming: tracker.streaming,
    };
    setLive((prev) =>
      prev.ttftMs === next.ttftMs &&
        prev.recentTps === next.recentTps &&
        prev.avgTps === next.avgTps &&
        prev.streaming === next.streaming
        ? prev
        : next,
    );
  }, [sessionKey, items, state]);

  return { metrics: live, noteSend };
}

export function composeTelemetry(
  workspace: WorkspaceTelemetryState | undefined,
  turn: SessionTurnMetrics | undefined,
  engine?: CliEngine,
  deviceId?: string,
  now = Date.now(),
  sessionTelemetry?: CliSessionTelemetry,
): ComposerTelemetryData | undefined {
  const providers = buildQuotaProviders(workspace?.quotas ?? null, deviceId, now);
  const targetProvider = engineToProviderId(engine);
  const preferred = providers.find((p) => p.id === targetProvider) ?? providers[0];

  const summary = workspace?.overview?.configured ? workspace.overview.summary : undefined;
  const rawCache = summary?.cacheHitRate?.value;
  const cacheHitRate = typeof rawCache === "number" && Number.isFinite(rawCache)
    ? Math.max(0, Math.min(100, rawCache <= 1 ? rawCache * 100 : rawCache))
    : null;

  const overviewTps = sanitizeTps(summary?.outputTps?.p50 ?? summary?.outputTps?.value);
  const liveStreamTps =
    (sessionTelemetry?.streaming ? sanitizeTps(sessionTelemetry.liveTps) : null) ??
    (turn?.streaming ? sanitizeTps(turn.recentTps) : null);
  const idleMedianTps =
    sanitizeTps(sessionTelemetry?.medianTps) ??
    overviewTps ??
    sanitizeTps(turn?.avgTps) ??
    sanitizeTps(sessionTelemetry?.liveTps) ??
    null;

  // Live decode TPS while streaming; verified median (P50) when idle. Keep pill/hover/popover consistent.
  const unifiedTps = liveStreamTps ?? idleMedianTps;
  const avgTps = unifiedTps;
  const recentTps = unifiedTps;
  const ttftMs = sanitizeTtft(sessionTelemetry?.ttftMs) ?? sanitizeTtft(turn?.ttftMs) ?? null;

  if (!preferred && avgTps === null && recentTps === null && cacheHitRate === null && ttftMs === null) {
    return undefined;
  }

  return {
    fiveHour: preferred?.fiveHour,
    weekly: preferred?.weekly,
    providers,
    preferredProviderId: preferred?.id,
    avgTps,
    recentTps,
    ttftMs,
    cacheHitRate,
  };
}
