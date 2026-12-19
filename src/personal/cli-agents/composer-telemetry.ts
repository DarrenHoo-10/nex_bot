import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { CliEngine, CliItem, CliSessionKey, CliSessionState, CliSessionTelemetry, CliSessionView } from "../../../shared/cli-agents";
import type {
  CliStatsOverviewResponse,
  CliStatsQuotaWindow,
  CliStatsQuotasResponse,
} from "../../../shared/cli-stats";
import { isFreshQuotaSample, quotaHarnessAccounts } from "../../../shared/cli-stats";
import { QUOTA_STATUS_LABELS } from "./quota-display";
import { LIVE_TPS_WINDOW_MS, LiveOutputRate } from "../../../shared/live-output-rate";
import { useStatsCache, useStatsRequest } from "./stats-cache";
import { useStatsToday } from "./TokenActivityCalendar";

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

export interface QuotaAccountSummary {
  id: string;
  label: string;
  harnessId: string;
  accountId?: string;
  sources: string;
  plan?: string;
  sampledAt: number;
  onDevice: boolean;
  live: boolean;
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
  accounts: QuotaAccountSummary[];
  preferredAccountId?: string;
  quotaMessage?: string;
  refreshQuotas?(): void;
  refreshing?: boolean;
  liveTps: number | null;
  ttftMs: number | null;
  cacheHitRate: number | null;
}

export interface WorkspaceTelemetryState {
  overview: CliStatsOverviewResponse | null;
  quotas: CliStatsQuotasResponse | null;
  quotaError?: boolean;
  quotaLoading?: boolean;
  quotaDenied?: boolean;
  refreshQuotas?(): void;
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

function quotaEngine(engine: CliEngine): string {
  if (engine === "agy") return "antigravity";
  if (engine === "claude") return "claude-code";
  return engine;
}

const quotaLabels: Record<string, string> = {
  antigravity: "Gemini", "claude-code": "Claude", codex: "Codex", zcode: "ZCode",
};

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

/** Use the same owner-scoped accounts as the dashboard. Device affinity only affects the initial selection. */
export function buildQuotaAccounts(
  quotas: CliStatsQuotasResponse | null, deviceId?: string, now = Date.now(), failed = false,
): QuotaAccountSummary[] {
  if (!quotas?.configured) return [];
  const result: QuotaAccountSummary[] = [];
  for (const { harnessId, accounts } of quotaHarnessAccounts(quotas.devices)) {
    for (const { id, agent, sources } of accounts) {
      const sampledAt = Date.parse(agent.observedAt);
      const windows: QuotaWindowSummary[] = [];
      const split = harnessId === "antigravity" || new Set(agent.windows.map(w => w.provider)).size > 1;
      for (const win of agent.windows) {
        if (win.resetsAt && (win.resetsAt < 1e12 ? win.resetsAt * 1000 : win.resetsAt) <= now) continue;
        if (!Number.isFinite(win.usedPercent)) continue;
        const scope = split && win.provider !== "Google" ? win.provider : undefined;
        const used = Math.max(0, Math.min(100, win.usedPercent));
        windows.push({
          label: [friendlyWindowLabel(win), scope].filter(Boolean).join(" · "),
          usedPercent: used, remainingPercent: Math.round((100 - used) * 100) / 100,
          windowMinutes: win.windowMinutes, resetsIn: formatResetCountdown(win.resetsAt, now), scope,
        });
      }
      // Freshness ranks the initial selection. The sample time identifies older readings.
      const ready = agent.status === "ready" || agent.status === "ok";
      const measured = ready || agent.status === "stale";
      const readable = measured && windows.length > 0 && Number.isFinite(sampledAt) && sampledAt > 0;
      const live = readable && ready && !failed && isFreshQuotaSample(sampledAt, now);
      const status = !windows.length && agent.windows.length ? "expired" : measured ? "unavailable" : agent.status;
      const pace = readable ? paceSummary(windows) : { label: QUOTA_STATUS_LABELS[status] ?? "暂不可用", tone: "idle" as const };
      result.push({
        id: JSON.stringify([harnessId, id]), harnessId, label: quotaLabels[harnessId] ?? harnessId,
        accountId: agent.accountId, plan: agent.plan, sampledAt, live,
        sources: sources.map(s => s.deviceName || s.installationId.slice(0, 8)).join("、"),
        onDevice: !!deviceId && sources.some(s => s.deviceId === deviceId || s.installationId === deviceId),
        statusLabel: pace.label, statusTone: pace.tone, windows: readable ? windows : [],
        fiveHour: readable ? summaryWindow(windows, 300) : undefined,
        weekly: readable ? summaryWindow(windows, 10080) : undefined,
      });
    }
  }
  return result;
}

/** A pinned selection changes the quota view only. Prefer the current engine and device on first open. */
export function selectedQuota(telemetry?: ComposerTelemetryData, selectedId?: string) {
  const accounts = telemetry?.accounts ?? [];
  return accounts.find(a => a.id === selectedId) ?? accounts.find(a => a.id === telemetry?.preferredAccountId)
    ?? accounts.find(a => a.live) ?? accounts[0];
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

/** Reuse the dashboard queries for the activity calendar and account quotas. */
export function useWorkspaceTelemetry(enabled: boolean): WorkspaceTelemetryState {
  const cache = useStatsCache();
  const day = useStatsToday();
  const todayQuery = useMemo(() => ({ range: "today" as const, tzOffsetMinutes: -new Date().getTimezoneOffset() }), [day]);
  const today = useStatsRequest(cache.overview, enabled, day, todayQuery);
  const quotas = useStatsRequest(cache.quotas, enabled, day);
  const overview = today.data;

  // A completed turn is an automatic refresh and respects the same deadlines as polling.
  const refresh = useCallback(() => {
    today.refreshIfDue();
    quotas.refreshIfDue();
  }, [today.refreshIfDue, quotas.refreshIfDue]);
  return useMemo(() => ({
    overview, quotas: quotas.data, refresh, quotaError: !!quotas.error, quotaLoading: quotas.loading,
    quotaDenied: quotas.denied, refreshQuotas: quotas.refresh,
  }), [overview, quotas.data, refresh, quotas.error, quotas.loading, quotas.denied, quotas.refresh]);
}

interface LiveItemStream {
  rate: LiveOutputRate;
  text: string;
  tokens: number;
}

interface LiveTracker {
  sessionKey: CliSessionKey;
  prevState: CliSessionState;
  turnStartedAt: number | null;
  firstTokenAt: number | null;
  knownIds: Set<string>;
  knownIdsReady: boolean;
  itemStreams: Map<string, LiveItemStream>;
  ttftMs: number | null;
  liveTps: number | null;
  expiresAt: number;
}

function newTracker(sessionKey: CliSessionKey, state: CliSessionState): LiveTracker {
  return {
    sessionKey, prevState: state, turnStartedAt: null, firstTokenAt: null,
    knownIds: new Set(), knownIdsReady: false, itemStreams: new Map(),
    ttftMs: null, liveTps: null, expiresAt: 0,
  };
}

/** Fallback for executors without stream telemetry: measure only observed growth of the same item.
 * Skips local token estimation whenever upstream stream telemetry is already supplied. */
export function useSessionTurnMetrics(
  sessionKey: CliSessionKey,
  state: CliSessionState,
  items: readonly CliItem[],
  upstream?: CliSessionTelemetry,
): { metrics: SessionTurnMetrics; noteSend(): void; observe(nextItems: readonly CliItem[]): void } {
  const trackerRef = useRef<LiveTracker | null>(null);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const latestItemsRef = useRef<readonly CliItem[]>(items);
  const prevPropItemsRef = useRef<readonly CliItem[]>(items);
  const needTps = !upstream;
  const needTtft = sanitizeTtft(upstream?.ttftMs) === null;
  const configRef = useRef({ sessionKey, state, needTps, needTtft });
  configRef.current = { sessionKey, state, needTps, needTtft };
  const [live, setLive] = useState<SessionTurnMetrics>({ ttftMs: null, liveTps: null });

  const clearTimer = useCallback(() => {
    if (timerRef.current !== null) {
      clearTimeout(timerRef.current);
      timerRef.current = null;
    }
  }, []);

  const noteSend = useCallback(() => {
    const { sessionKey: key, state: curState, needTps: trackTps, needTtft: trackTtft } = configRef.current;
    if (trackerRef.current?.sessionKey !== key) {
      trackerRef.current = newTracker(key, curState);
    }
    const tracker = trackerRef.current;
    tracker.turnStartedAt = Date.now();
    tracker.firstTokenAt = null;
    if (trackTps || trackTtft) {
      tracker.knownIds = new Set(latestItemsRef.current.map(item => item.id));
      tracker.knownIdsReady = true;
    } else {
      tracker.knownIdsReady = false;
      if (tracker.knownIds.size) tracker.knownIds.clear();
    }
    tracker.itemStreams.clear();
    tracker.liveTps = null;
    tracker.expiresAt = 0;
    clearTimer();
    setLive(prev => prev.liveTps === null ? prev : { ...prev, liveTps: null });
  }, [clearTimer]);

  const sync = useCallback((currentItems: readonly CliItem[]) => {
    const { sessionKey: key, state: curState, needTps: trackTps, needTtft: trackTtft } = configRef.current;
    if (trackerRef.current?.sessionKey !== key) {
      trackerRef.current = newTracker(key, curState);
      clearTimer();
    }
    const tracker = trackerRef.current;
    if (!trackTps && (tracker.itemStreams.size > 0 || tracker.liveTps !== null || tracker.expiresAt !== 0)) {
      tracker.itemStreams.clear();
      tracker.liveTps = null;
      tracker.expiresAt = 0;
      clearTimer();
    }
    if (!trackTps && !trackTtft) {
      tracker.prevState = curState;
      tracker.knownIdsReady = false;
      if (tracker.knownIds.size) tracker.knownIds.clear();
      if (curState !== "running") {
        tracker.turnStartedAt = null;
        tracker.firstTokenAt = null;
      }
      const next = { liveTps: null, ttftMs: tracker.ttftMs };
      setLive(prev => prev.liveTps === next.liveTps && prev.ttftMs === next.ttftMs ? prev : next);
      return;
    }

    const now = Date.now();
    if (curState === "running" && tracker.prevState !== "running" && tracker.turnStartedAt === null) {
      tracker.turnStartedAt = now;
      tracker.firstTokenAt = null;
      tracker.knownIds = new Set(currentItems.map(item => item.id));
      tracker.knownIdsReady = true;
      tracker.itemStreams.clear();
    }
    tracker.prevState = curState;
    if (curState === "running") {
      if (!tracker.knownIdsReady) {
        tracker.knownIds = new Set(currentItems.map(item => item.id));
        tracker.knownIdsReady = true;
      }
      const waitingTtft = trackTtft && tracker.turnStartedAt !== null && tracker.firstTokenAt === null;
      if (trackTps || waitingTtft) {
        for (const item of currentItems) {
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
            trackTtft &&
            tracker.turnStartedAt !== null &&
            tracker.firstTokenAt === null &&
            (item.kind === "assistant" || item.kind === "thinking" || item.kind === "tool")
          ) {
            tracker.firstTokenAt = now;
            const ttft = sanitizeTtft(now - tracker.turnStartedAt);
            if (ttft !== null) tracker.ttftMs = ttft;
            if (!trackTps) break;
          }
          if (!trackTps || (item.kind !== "assistant" && item.kind !== "thinking")) continue;
          let stream = tracker.itemStreams.get(item.id);
          if (!stream) {
            stream = { rate: new LiveOutputRate(), text: item.text, tokens: estimateTokens(item.text) };
            tracker.itemStreams.set(item.id, stream);
          } else {
            if (stream.text === item.text) continue;
            // estimateTokens is additive per code unit; only scan the appended suffix during normal streaming.
            stream.tokens = item.text.startsWith(stream.text)
              ? stream.tokens + estimateTokens(item.text.slice(stream.text.length))
              : estimateTokens(item.text);
            stream.text = item.text;
          }
          const speed = stream.rate.observe(now, stream.tokens);
          if (speed !== null) {
            tracker.liveTps = speed;
            tracker.expiresAt = now + LIVE_TPS_WINDOW_MS;
          }
        }
      }
    } else {
      tracker.turnStartedAt = null;
      tracker.firstTokenAt = null;
      tracker.expiresAt = 0;
      tracker.itemStreams.clear();
      tracker.knownIdsReady = false;
      if (tracker.knownIds.size) tracker.knownIds.clear();
    }

    if (tracker.expiresAt <= now) tracker.liveTps = null;
    const next = { liveTps: tracker.liveTps, ttftMs: tracker.ttftMs };
    setLive(prev => prev.liveTps === next.liveTps && prev.ttftMs === next.ttftMs ? prev : next);
    clearTimer();
    if (tracker.liveTps === null) return;
    // A paused stream may never send another transcript update to clear its last reading.
    timerRef.current = setTimeout(() => {
      timerRef.current = null;
      tracker.liveTps = null;
      setLive(prev => prev.liveTps === null ? prev : { ...prev, liveTps: null });
    }, Math.max(0, tracker.expiresAt - now));
  }, [clearTimer]);

  const observe = useCallback((nextItems: readonly CliItem[]) => {
    latestItemsRef.current = nextItems;
    sync(nextItems);
  }, [sync]);

  useEffect(() => {
    if (items !== prevPropItemsRef.current) {
      prevPropItemsRef.current = items;
      latestItemsRef.current = items;
    } else if (trackerRef.current && trackerRef.current.sessionKey !== sessionKey) {
      latestItemsRef.current = items;
    }
    sync(latestItemsRef.current);
  }, [sessionKey, state, items, needTps, needTtft, sync]);

  useEffect(() => clearTimer, [clearTimer]);

  return { metrics: live, noteSend, observe };
}

export function composeTelemetry(
  workspace: WorkspaceTelemetryState | undefined,
  turn: SessionTurnMetrics | undefined,
  session: Pick<CliSessionView, "engine" | "deviceId" | "context" | "telemetry" | "online" | "state">,
): ComposerTelemetryData | undefined {
  const { engine, deviceId, telemetry: sessionTelemetry } = session;
  const response = workspace?.quotas;
  const failed = !!(workspace?.quotaError || response?.error);
  const accounts = workspace?.quotaDenied ? [] : buildQuotaAccounts(response ?? null, deviceId, Date.now(), failed);
  const matching = accounts.filter(a => a.harnessId === quotaEngine(engine));
  const preferred = matching.find(a => a.onDevice && a.live) ?? matching.find(a => a.onDevice)
    ?? matching.find(a => a.live) ?? matching[0];
  const quotaMessage = workspace?.quotaDenied ? "无权查看额度"
    : failed ? (accounts.length ? "刷新失败" : "额度读取失败") : undefined;

  const rate = session.context?.cacheHitRate;
  const cacheHitRate = typeof rate === "number" && rate >= 0 && rate <= 1 ? rate * 100 : null;

  // Once the executor reports a stream end, a delayed transcript update must not revive it.
  let liveTps: number | null = null;
  if (session.online && session.state === "running") {
    liveTps = sessionTelemetry
      ? (sessionTelemetry.streaming ? sanitizeTps(sessionTelemetry.liveTps) : null)
      : sanitizeTps(turn?.liveTps);
  }
  const ttftMs = sanitizeTtft(sessionTelemetry?.ttftMs) ?? sanitizeTtft(turn?.ttftMs) ?? null;

  if (!workspace && liveTps === null && cacheHitRate === null && ttftMs === null) {
    return undefined;
  }

  return {
    accounts, preferredAccountId: preferred?.id, quotaMessage,
    refreshQuotas: workspace?.quotaDenied ? undefined : workspace?.refreshQuotas,
    refreshing: workspace?.quotaLoading,
    liveTps,
    ttftMs,
    cacheHitRate,
  };
}
