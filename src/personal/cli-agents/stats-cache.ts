import { createContext, useCallback, useContext, useEffect, useMemo, useSyncExternalStore } from "react";
import type { CliStatsModelsResponse, CliStatsOverviewResponse, CliStatsQuotasResponse, CliStatsSkillsResponse } from "../../../shared/cli-stats";
import { shanghaiDate } from "../todo/calendar-model";
import { cliErrorText, fetchStatsModels, fetchStatsOverview, fetchStatsQuotas, fetchStatsSkills, type CliStatsQuery } from "./api";
import { tokenStack } from "./stats-series";

const MINUTE = 60_000;
const REFRESH_MS = 5 * MINUTE;
const MAX_QUERIES = 12;

type ResponseStatus = { configured: boolean; error?: string };
type Snapshot<T> = { data: T | null; loading: boolean; error: string; denied?: boolean; updatedAt: number; nextRefresh: number };
export type ModelsSnapshot = CliStatsModelsResponse & { stack: ReturnType<typeof tokenStack> };

// A request belongs to the workspace, not the first view that happened to need it.
// Switching views can reuse an in-flight request; each view only reads its own key.
class StatsResource<T extends ResponseStatus> {
  private readonly entries = new Map<string, Snapshot<T>>();
  private readonly pending = new Map<string, AbortController>();
  private readonly listeners = new Set<() => void>();

  constructor(
    private readonly fetch: (query: CliStatsQuery | undefined, signal: AbortSignal) => Promise<T>,
    private readonly onAccessDenied: (error: string) => void,
    private readonly interval = REFRESH_MS,
  ) {}

  read(key: string) { return this.entries.get(key); }
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };

  clear(accessError?: string) {
    this.pending.forEach((controller) => controller.abort());
    this.pending.clear();
    if (!accessError) {
      this.entries.clear();
      return;
    }
    // A revoked login invalidates every tab. Keep just a retry deadline for mounted views.
    const denied = { data: null, loading: false, error: accessError, updatedAt: 0, nextRefresh: Date.now() + MINUTE, denied: true };
    for (const key of this.entries.keys()) this.entries.set(key, denied);
    this.listeners.forEach((listener) => listener());
  }

  private publish(key: string, entry: Snapshot<T>) {
    this.entries.delete(key);
    this.entries.set(key, entry);
    if (this.entries.size > MAX_QUERIES) {
      const oldest = this.entries.keys().next().value!;
      this.pending.get(oldest)?.abort();
      this.pending.delete(oldest);
      this.entries.delete(oldest);
    }
    this.listeners.forEach((listener) => listener());
  }

  async refresh(key: string, query: CliStatsQuery | undefined, force = false) {
    const previous = this.read(key);
    if (previous?.loading || (!force && previous && previous.nextRefresh > Date.now())) return;
    const controller = new AbortController();
    this.pending.set(key, controller);
    const cached = previous?.data?.configured ? previous.data : null;
    const updatedAt = previous?.updatedAt ?? 0;
    this.publish(key, { data: cached, updatedAt, loading: true, error: "", nextRefresh: 0 });
    let data: T | null = null;
    let error = "";
    try {
      data = await this.fetch(query, controller.signal);
      error = data.error ?? "";
    } catch (cause) {
      if (controller.signal.aborted) return;
      error = cliErrorText(cause, "统计数据加载失败");
      if (cause instanceof Error && "status" in cause && (cause.status === 401 || cause.status === 403 || cause.status === 409)) {
        this.onAccessDenied(error);
        return;
      }
    }
    if (controller.signal.aborted) return;
    this.pending.delete(key);
    const now = Date.now();
    if (error) {
      // Do not turn a temporary failure into a blank screen or mark old data as fresh.
      this.publish(key, { data: cached, updatedAt, loading: false, error, nextRefresh: now + MINUTE });
    } else {
      const incomplete = !data?.configured || ("trendUnavailable" in data && data.trendUnavailable);
      this.publish(key, { data, updatedAt: now, loading: false, error: "", nextRefresh: now + (incomplete ? MINUTE : this.interval) });
    }
  }
}

export class StatsCache {
  private readonly palettes = { by_model: [] as readonly string[], by_harness: [] as readonly string[] };
  clear = (accessError?: string) => {
    this.overview.clear(accessError);
    this.models.clear(accessError);
    this.skills.clear(accessError);
    this.quotas.clear(accessError);
    this.palettes.by_model = [];
    this.palettes.by_harness = [];
  };

  readonly overview = new StatsResource<CliStatsOverviewResponse>((q, signal) => fetchStatsOverview(q, signal), this.clear);
  readonly models = new StatsResource<ModelsSnapshot>(async (query, signal) => {
    const data = await fetchStatsModels(query, signal);
    const mode = query?.mode === "by_harness" ? "by_harness" : "by_model";
    const stack = tokenStack(data.trendPoints, data.seriesKeys, this.palettes[mode]);
    if (!signal.aborted && data.configured && !data.error) this.palettes[mode] = stack.palette;
    return { ...data, stack };
  }, this.clear);
  readonly skills = new StatsResource<CliStatsSkillsResponse>((q, signal) => fetchStatsSkills(q, signal), this.clear);
  readonly quotas = new StatsResource<CliStatsQuotasResponse>((q, signal) => fetchStatsQuotas(q, signal), this.clear, MINUTE);
}

export const StatsCacheContext = createContext<StatsCache | null>(null);

// AgentDesktop owns one in-memory cache per login, Core, boot and privacy epoch.
// A standalone dashboard without a provider gets a private cache, never a global fallback.
export function useStatsCache(scope?: string) {
  const shared = useContext(StatsCacheContext);
  const cache = useMemo(() => shared ?? new StatsCache(), [shared, scope]);
  useEffect(() => shared ? undefined : cache.clear, [shared, cache]);
  return cache;
}

export function useStatsRequest<T extends ResponseStatus>(
  resource: StatsResource<T>, enabled: boolean, day: string, query?: CliStatsQuery,
) {
  const key = JSON.stringify([day, query], Object.keys(query ?? {}).sort());
  const entry = useSyncExternalStore(resource.subscribe, () => resource.read(key), () => undefined);
  const refresh = useCallback(() => { void resource.refresh(key, query, true); }, [resource, key, query]);
  const refreshIfDue = useCallback(() => {
    if (enabled && !document.hidden && day === shanghaiDate()) void resource.refresh(key, query);
  }, [resource, enabled, day, key, query]);
  useEffect(() => {
    if (!enabled || entry?.loading) return;
    let timer: number;
    const schedule = () => {
      window.clearTimeout(timer);
      if (document.hidden) return;
      const remaining = (entry?.nextRefresh ?? 0) - Date.now();
      if (remaining > 0) timer = window.setTimeout(schedule, remaining);
      else refreshIfDue();
    };
    schedule();
    document.addEventListener("visibilitychange", schedule);
    return () => {
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", schedule);
    };
  }, [enabled, entry, refreshIfDue]);
  return {
    data: entry?.data ?? null, loading: entry?.loading ?? enabled, error: entry?.error,
    denied: entry?.denied, updatedAt: entry?.updatedAt, refresh, refreshIfDue,
  };
}
