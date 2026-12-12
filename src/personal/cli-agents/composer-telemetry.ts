// Live composer telemetry: combines TokenDance quota/overview snapshots with
// per-session TTFT and live output TPS.
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { CliEngine, CliItem, CliSessionKey, CliSessionState, CliSessionView } from "../../../shared/cli-agents";
import type {
  CliStatsOverviewResponse,
  CliStatsQuotaWindow,
  CliStatsQuotasResponse,
} from "../../../shared/cli-stats";
import { isFreshQuotaSample } from "../../../shared/cli-stats";
import { LIVE_TPS_WINDOW_MS, LiveOutputRate } from "../../../shared/live-output-rate";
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
  scope?: string;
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
  liveTps: number | null;
}

export interface ComposerTelemetryData {
  fiveHour?: QuotaWindowSummary;
  weekly?: QuotaWindowSummary;
  providers: QuotaProviderSummary[];
  preferredProviderId?: string;
  liveTps: number | null;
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
  return tps.toFixed(0);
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

function friendlyWindowLabel(w: CliStatsQuotaWindow): string {
  if (w.windowMinutes === 300) return "5h窗口";
  if (w.windowMinutes === 10080) return "周额度";
  if (w.windowMinutes === 1440) return "每日额度";
  return w.label;
}

function summaryWindow(windows: QuotaWindowSummary[], minutes: number): QuotaWindowSummary | undefined {
  const matching = windows.filter(w => w.windowMinutes === minutes);
  return matching.find(w => !w.scope) ?? (matching.length === 1 ? matching[0] : undefined);
}

function paceSummary(windows: readonly QuotaWindowSummary[]): { label: string; tone: "ok" | "tight" | "exhaust" | "idle" } {
  if (windows.some((w) => w.remainingPercent <= 5)) return { label: "紧张", tone: "exhaust" };
  if (windows.some((w) => w.remainingPercent <= 25)) return { label: "偏紧", tone: "tight" };
  if (windows.some((w) => w.remainingPercent > 0)) return { label: "充裕", tone: "ok" };
  return { label: "空闲", tone: "idle" };
}

export function buildQuotaProviders(
  quotas: CliStatsQuotasResponse | null,
  deviceId?: string,
  now = Date.now(),
): QuotaProviderSummary[] {
  if (!quotas?.configured || !quotas.devices?.length) return [];
  const byProvider = new Map<string, { installationId: string; harnessId: string; windows: QuotaWindowSummary[] }>();

  for (const device of quotas.devices) {
    for (const agent of device.agents ?? []) {
      if (deviceId && device.deviceId !== deviceId && device.installationId !== deviceId
        && !agent.sources?.some(s => s.deviceId === deviceId || s.installationId === deviceId)) continue;
      if (!["ready", "ok"].includes(agent.status) || !isFreshQuotaSample(Date.parse(agent.observedAt), now)) continue;
      for (const win of agent.windows) {
        if (win.resetsAt && (win.resetsAt < 1e12 ? win.resetsAt * 1000 : win.resetsAt) <= now) continue;
        const providerId = normalizeProviderId(agent.harnessId, win.provider);
        const existing = byProvider.get(providerId);
        if (existing && existing.installationId !== device.installationId) continue;
        const scope = /^(agy|antigravity)$/i.test(agent.harnessId) && win.provider !== "Google" ? win.provider : undefined;
        const used = Math.max(0, Math.min(100, win.usedPercent));
        const remaining = Math.round((100 - used) * 100) / 100;
        const mapped: QuotaWindowSummary = {
          label: [friendlyWindowLabel(win), scope].filter(Boolean).join(" · "),
          remainingPercent: remaining,
          usedPercent: used,
          windowMinutes: win.windowMinutes,
          resetsIn: formatResetCountdown(win.resetsAt, now),
          scope,
        };
        if (!existing) {
          byProvider.set(providerId, { installationId: device.installationId, harnessId: agent.harnessId, windows: [mapped] });
        } else if (!existing.windows.some((entry) => entry.label === mapped.label)) {
          existing.windows.push(mapped);
        }
      }
    }
  }

  const result: QuotaProviderSummary[] = [];
  for (const [id, entry] of byProvider.entries()) {
    const fiveHour = summaryWindow(entry.windows, 300);
    const weekly = summaryWindow(entry.windows, 10080);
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

/**
 * Historical transcript timestamps only record completed block write times, not decode spans;
 * dividing token counts by cross-block spans causes artificial spikes and tool-call dilution.
 * Kept as a no-op export for compatibility — verified streaming TPS comes from StreamObserver or live in-place deltas.
 */
export function deriveHistoricalTurnMetrics(_items: readonly CliItem[]) {
  return { ttftMs: null, recentTps: null, avgTps: null, streaming: false };
}

/** Shared workspace-level polling for cache hit rate and quotas. */
export function useWorkspaceTelemetry(enabled: boolean): WorkspaceTelemetryState {
  const [overview, setOverview] = useState<CliStatsOverviewResponse | null>(null);
  const [quotas, setQuotas] = useState<CliStatsQuotasResponse | null>(null);
  const [tick, setTick] = useState(0);
  const refreshedAt = useRef(0);

  const refresh = useCallback(() => {
    refreshedAt.current = 0;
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
        if (todayOv || quotaRes) refreshedAt.current = Date.now();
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

    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      await load();
      if (alive) timer = setTimeout(poll, 60_000);
    };
    const remaining = refreshedAt.current + 60_000 - Date.now();
    if (refreshedAt.current && remaining > 0) timer = setTimeout(poll, remaining);
    else void poll();
    return () => {
      alive = false;
      controller.abort();
      clearTimeout(timer);
    };
  }, [enabled, tick]);

  return useMemo(() => ({ overview, quotas, refresh }), [overview, quotas, refresh]);
}

interface LiveTracker {
  sessionKey: CliSessionKey;
  prevState: CliSessionState;
  turnStartedAt: number | null;
  firstTokenAt: number | null;
  knownIds: Set<string>;
  itemStreams: Map<string, LiveOutputRate>;
  ttftMs: number | null;
  liveTps: number | null;
  expiresAt: number;
}

function newTracker(sessionKey: CliSessionKey, state: CliSessionState, items: readonly CliItem[]): LiveTracker {
  return {
    sessionKey, prevState: state, turnStartedAt: null, firstTokenAt: null,
    knownIds: new Set(items.map(item => item.id)), itemStreams: new Map(),
    ttftMs: null, liveTps: null, expiresAt: 0,
  };
}

/** Fallback for executors without stream telemetry: measure only observed growth of the same item. */
export function useSessionTurnMetrics(
  sessionKey: CliSessionKey,
  state: CliSessionState,
  items: readonly CliItem[],
): { metrics: SessionTurnMetrics; noteSend(): void } {
  const trackerRef = useRef<LiveTracker | null>(null);
  const [live, setLive] = useState<SessionTurnMetrics>({ ttftMs: null, liveTps: null });

  const noteSend = useCallback(() => {
    const tracker = trackerRef.current;
    if (!tracker) return;
    tracker.turnStartedAt = Date.now();
    tracker.firstTokenAt = null;
    tracker.knownIds = new Set(items.map(item => item.id));
    tracker.itemStreams.clear();
    tracker.liveTps = null;
    tracker.expiresAt = 0;
    setLive(prev => prev.liveTps === null ? prev : { ...prev, liveTps: null });
  }, [items]);

  useEffect(() => {
    if (trackerRef.current?.sessionKey !== sessionKey) {
      trackerRef.current = newTracker(sessionKey, state, items);
    }
    const tracker = trackerRef.current;
    const now = Date.now();
    if (state === "running" && tracker.prevState !== "running" && tracker.turnStartedAt === null) {
      tracker.turnStartedAt = now;
      tracker.firstTokenAt = null;
      tracker.knownIds = new Set(items.map(item => item.id));
      tracker.itemStreams.clear();
    }
    tracker.prevState = state;
    if (state === "running") {
      for (const item of items) {
        if (tracker.knownIds.has(item.id)) continue;
        if (item.kind === "turn") {
          tracker.knownIds.add(item.id);
          for (const id of tracker.itemStreams.keys()) tracker.knownIds.add(id);
          tracker.itemStreams.clear();
          tracker.liveTps = null;
          tracker.expiresAt = 0;
          continue;
        }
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
        let rate = tracker.itemStreams.get(item.id);
        if (!rate) {
          rate = new LiveOutputRate();
          tracker.itemStreams.set(item.id, rate);
        }
        const speed = rate.observe(now, estimateTokens(item.text));
        if (speed !== null) {
          tracker.liveTps = speed;
          tracker.expiresAt = now + LIVE_TPS_WINDOW_MS;
        }
      }
    } else {
      tracker.turnStartedAt = null;
      tracker.firstTokenAt = null;
      tracker.expiresAt = 0;
      tracker.itemStreams.clear();
      tracker.knownIds = new Set(items.map(item => item.id));
    }

    if (tracker.expiresAt <= now) tracker.liveTps = null;
    const next = { liveTps: tracker.liveTps, ttftMs: tracker.ttftMs };
    setLive(prev => prev.liveTps === next.liveTps && prev.ttftMs === next.ttftMs ? prev : next);
    if (tracker.liveTps === null) return;
    // A paused stream may never send another transcript update to clear its last reading.
    const timer = setTimeout(() => {
      tracker.liveTps = null;
      setLive(prev => prev.liveTps === null ? prev : { ...prev, liveTps: null });
    }, tracker.expiresAt - now);
    return () => clearTimeout(timer);
  }, [sessionKey, items, state]);

  return { metrics: live, noteSend };
}

export function composeTelemetry(
  workspace: WorkspaceTelemetryState | undefined,
  turn: SessionTurnMetrics | undefined,
  session: Pick<CliSessionView, "engine" | "deviceId" | "telemetry" | "online" | "state">,
  now = Date.now(),
): ComposerTelemetryData | undefined {
  const { engine, deviceId, telemetry: sessionTelemetry } = session;
  const providers = buildQuotaProviders(workspace?.quotas ?? null, deviceId, now);
  const targetProvider = engineToProviderId(engine);
  const preferred = providers.find((p) => p.id === targetProvider);

  const summary = workspace?.overview?.configured ? workspace.overview.summary : undefined;
  const rawCache = summary?.cacheHitRate?.value;
  const cacheHitRate = typeof rawCache === "number" && Number.isFinite(rawCache)
    ? Math.max(0, Math.min(100, rawCache <= 1 ? rawCache * 100 : rawCache))
    : null;

  // Once the executor reports a stream end, a delayed transcript update must not revive it.
  let liveTps: number | null = null;
  if (session.online && session.state === "running") {
    liveTps = sessionTelemetry
      ? (sessionTelemetry.streaming ? sanitizeTps(sessionTelemetry.liveTps) : null)
      : sanitizeTps(turn?.liveTps);
  }
  const ttftMs = sanitizeTtft(sessionTelemetry?.ttftMs) ?? sanitizeTtft(turn?.ttftMs) ?? null;

  if (!providers.length && liveTps === null && cacheHitRate === null && ttftMs === null) {
    return undefined;
  }

  return {
    fiveHour: preferred?.fiveHour,
    weekly: preferred?.weekly,
    providers,
    preferredProviderId: preferred?.id,
    liveTps,
    ttftMs,
    cacheHitRate,
  };
}
