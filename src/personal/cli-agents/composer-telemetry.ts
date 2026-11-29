// Live composer telemetry: combines TokenDance quota/overview snapshots with
// real-time per-session streaming TTFT and recent output TPS.
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { CliEngine, CliItem, CliSessionKey, CliSessionState } from "../../../shared/cli-agents";
import type {
  CliStatsOverviewResponse,
  CliStatsQuotaPace,
  CliStatsQuotaWindow,
  CliStatsQuotasResponse,
} from "../../../shared/cli-stats";
import { fetchStatsOverview, fetchStatsQuotas } from "./api";

export const NEXAGENT_COMPANIONS_KEY = "nexagent.companions";
export const NEXAGENT_TEST_TUBE_KEY = "nexagent.testtube";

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

export function readTestTubeEnabled(): boolean {
  try {
    return localStorage.getItem(NEXAGENT_TEST_TUBE_KEY) !== "0";
  } catch {
    return true;
  }
}

export function writeTestTubeEnabled(enabled: boolean): void {
  try {
    localStorage.setItem(NEXAGENT_TEST_TUBE_KEY, enabled ? "1" : "0");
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
      if (!agent.windows?.length) continue;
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

/** Extracts approximate TTFT & TPS from the most recent completed user -> assistant turn in history. */
export function deriveHistoricalTurnMetrics(items: readonly CliItem[]): SessionTurnMetrics {
  if (!items.length) return { ttftMs: null, recentTps: null, avgTps: null };
  let lastUserIdx = -1;
  for (let i = items.length - 1; i >= 0; i--) {
    if (items[i].kind === "user") {
      lastUserIdx = i;
      break;
    }
  }
  if (lastUserIdx < 0) return { ttftMs: null, recentTps: null, avgTps: null };
  const userItem = items[lastUserIdx];
  let firstReplyTs: number | null = null;
  let lastReplyTs: number | null = null;
  let totalTokens = 0;
  for (let i = lastUserIdx + 1; i < items.length; i++) {
    const item = items[i];
    if (item.kind === "assistant" || item.kind === "thinking") {
      if (firstReplyTs === null) firstReplyTs = item.ts;
      lastReplyTs = item.ts;
      totalTokens += estimateTokens(item.text);
    } else if (item.kind === "turn" && item.phase === "ended") {
      if (firstReplyTs !== null) lastReplyTs = Math.max(lastReplyTs ?? item.ts, item.ts);
    }
  }
  const ttftRaw = firstReplyTs !== null ? firstReplyTs - userItem.ts : null;
  const ttftMs = ttftRaw !== null && ttftRaw >= 50 && ttftRaw <= 120_000 ? ttftRaw : null;
  const spanSec = firstReplyTs !== null && lastReplyTs !== null ? (lastReplyTs - firstReplyTs) / 1000 : 0;
  const rawTps = spanSec >= 0.5 && totalTokens >= 8 ? totalTokens / spanSec : null;
  const recentTps = rawTps !== null && rawTps >= 1 && rawTps <= 600 ? Math.round(rawTps * 10) / 10 : null;
  return { ttftMs, recentTps, avgTps: recentTps };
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
            (todayOv.summary.cacheHitRate.value !== null || todayOv.summary.outputTps.value !== null),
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

interface LiveTracker {
  sessionKey: CliSessionKey;
  turnStartedAt: number | null;
  firstTokenAt: number | null;
  baselineTokens: number;
  knownIds: Set<string>;
  samples: number[];
  ttftMs: number | null;
  recentTps: number | null;
}

/** Computes real-time TTFT and streaming TPS for the currently active session. */
export function useSessionTurnMetrics(
  sessionKey: CliSessionKey,
  state: CliSessionState,
  items: readonly CliItem[],
): { metrics: SessionTurnMetrics; noteSend(): void } {
  const trackerRef = useRef<LiveTracker>({
    sessionKey,
    turnStartedAt: null,
    firstTokenAt: null,
    baselineTokens: 0,
    knownIds: new Set(),
    samples: [],
    ttftMs: null,
    recentTps: null,
  });
  const [live, setLive] = useState<SessionTurnMetrics>({ ttftMs: null, recentTps: null, avgTps: null });

  const sumAssistantTokens = useCallback((list: readonly CliItem[], skipIds: ReadonlySet<string>) => {
    let total = 0;
    for (const item of list) {
      if ((item.kind === "assistant" || item.kind === "thinking") && !skipIds.has(item.id)) {
        total += estimateTokens(item.text);
      }
    }
    return total;
  }, []);

  // Reset live tracker on session change
  useEffect(() => {
    if (trackerRef.current.sessionKey !== sessionKey) {
      trackerRef.current = {
        sessionKey,
        turnStartedAt: null,
        firstTokenAt: null,
        baselineTokens: 0,
        knownIds: new Set(items.map((item) => item.id)),
        samples: [],
        ttftMs: null,
        recentTps: null,
      };
      setLive({ ttftMs: null, recentTps: null, avgTps: null });
    }
  }, [sessionKey, items]);

  const noteSend = useCallback(() => {
    const tracker = trackerRef.current;
    tracker.turnStartedAt = Date.now();
    tracker.firstTokenAt = null;
    tracker.knownIds = new Set(items.map((item) => item.id));
    tracker.baselineTokens = 0;
  }, [items]);

  useEffect(() => {
    const tracker = trackerRef.current;
    const now = Date.now();

    if (state === "running" && tracker.turnStartedAt === null) {
      // Session became running externally (e.g. from terminal or another client)
      tracker.turnStartedAt = now;
      tracker.firstTokenAt = null;
      tracker.knownIds = new Set(items.map((item) => item.id));
      tracker.baselineTokens = 0;
      return;
    }

    if (tracker.turnStartedAt !== null) {
      const generatedTokens = sumAssistantTokens(items, tracker.knownIds);
      if (generatedTokens > 0) {
        if (tracker.firstTokenAt === null) {
          tracker.firstTokenAt = now;
          const delta = Math.max(50, now - tracker.turnStartedAt);
          if (delta <= 120_000) tracker.ttftMs = delta;
          tracker.baselineTokens = generatedTokens;
        }
        const elapsedSec = (now - tracker.firstTokenAt) / 1000;
        if (elapsedSec >= 0.45 && generatedTokens >= 5) {
          const speed = Math.min(600, Math.max(1, generatedTokens / elapsedSec));
          tracker.recentTps = Math.round(speed * 10) / 10;
        }
      }

      if (state !== "running") {
        if (tracker.recentTps !== null) {
          tracker.samples = [...tracker.samples.slice(-9), tracker.recentTps];
        }
        tracker.turnStartedAt = null;
        tracker.firstTokenAt = null;
      }

      const avg = tracker.samples.length
        ? Math.round((tracker.samples.reduce((sum, v) => sum + v, 0) / tracker.samples.length) * 10) / 10
        : tracker.recentTps;
      setLive({ ttftMs: tracker.ttftMs, recentTps: tracker.recentTps, avgTps: avg });
    }
  }, [items, state, sumAssistantTokens]);

  const historical = useMemo(() => deriveHistoricalTurnMetrics(items), [items]);
  const metrics = useMemo<SessionTurnMetrics>(
    () => ({
      ttftMs: live.ttftMs ?? historical.ttftMs,
      recentTps: live.recentTps ?? historical.recentTps,
      avgTps: live.avgTps ?? historical.avgTps,
    }),
    [live, historical],
  );

  return { metrics, noteSend };
}

export function composeTelemetry(
  workspace: WorkspaceTelemetryState | undefined,
  turn: SessionTurnMetrics | undefined,
  engine?: CliEngine,
  deviceId?: string,
  now = Date.now(),
): ComposerTelemetryData | undefined {
  const providers = buildQuotaProviders(workspace?.quotas ?? null, deviceId, now);
  const targetProvider = engineToProviderId(engine);
  const preferred = providers.find((p) => p.id === targetProvider) ?? providers[0];

  const summary = workspace?.overview?.configured ? workspace.overview.summary : undefined;
  const rawCache = summary?.cacheHitRate?.value;
  const cacheHitRate = typeof rawCache === "number" && Number.isFinite(rawCache)
    ? Math.max(0, Math.min(100, rawCache <= 1 ? rawCache * 100 : rawCache))
    : null;

  const rawOverviewTps = summary?.outputTps?.value;
  const overviewTps = typeof rawOverviewTps === "number" && Number.isFinite(rawOverviewTps) && rawOverviewTps > 0
    ? Math.round(rawOverviewTps * 10) / 10
    : null;

  const avgTps = overviewTps ?? turn?.avgTps ?? turn?.recentTps ?? null;
  const recentTps = turn?.recentTps ?? overviewTps ?? null;
  const ttftMs = turn?.ttftMs ?? null;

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
