// Signed S2S client from nex_bot Core to TokenDance Server (`/api/internal/nex/*`).
// Handles HMAC-SHA256 authentication, 30s TTL caching for read queries, deviceId <->
// installationId enrichment, and graceful degradation when unconfigured or unreachable.

import { createHash, createHmac } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import http from "node:http";
import https from "node:https";
import { isIP } from "node:net";
import type { CoreStore } from "../store.ts";
import type {
  CliStatsActivityItem,
  CliStatsActivityResponse,
  CliStatsBreakdownItem,
  CliStatsDeviceOption,
  CliStatsMetric,
  CliStatsModelsResponse,
  CliStatsOverviewResponse,
  CliStatsQuotaDeviceGroup,
  CliStatsQuotasResponse,
  CliStatsRanking,
  CliStatsSkillItem,
  CliStatsSkillsResponse,
  CliStatsSummary,
  CliStatsSyncInfo,
  CliStatsTrendPoint,
  CollectorBootstrapPayload,
} from "../../../shared/cli-stats.ts";

export interface TokenDanceConfig {
  baseUrl: string;
  /** Optional ZeroTier / private IP override for TCP connect while preserving baseUrl Host & TLS SNI. */
  connectHost?: string;
  /** Optional public URL handed to remote desktop collectors during bootstrap (defaults to baseUrl). */
  publicBaseUrl?: string;
  internalSecret: string;
  timeoutMs?: number;
  cacheTtlMs?: number;
}

export interface CoreDeviceEntry {
  id: string;
  name: string;
  platform: string;
  online: boolean;
  tokendanceInstallationId?: string;
  collectorOwner?: "tokendance" | "nexbot" | "none";
}

export interface StatsQueryParams {
  range?: string;
  from?: string;
  to?: string;
  agent?: string;
  model?: string;
  deviceId?: string;
  installationId?: string;
  mode?: string;
  tzOffsetMinutes?: number;
  cursor?: string;
  limit?: number;
}

export interface OwnerNexIdentity {
  nexUserId: string;
  displayName?: string;
}

const DEFAULT_TIMEOUT_MS = 8_000;
const DEFAULT_CACHE_TTL_MS = 30_000;
const MAX_CACHE_ENTRIES = 200;

class TokenDanceHttpError extends Error {
  constructor(
    public readonly status: number,
    message: string,
  ) {
    super(message);
  }
}

export function tokendanceConfigFromEnv(env: NodeJS.ProcessEnv = process.env): TokenDanceConfig | undefined {
  const rawBase = (env.NEX_TOKENDANCE_API_BASE_URL ?? env.TOKENDANCE_API_BASE_URL ?? "").trim().replace(/\/+$/, "");
  const connectHost = (env.NEX_TOKENDANCE_CONNECT_HOST ?? env.TOKENDANCE_CONNECT_HOST ?? "").trim() || undefined;
  const publicBaseUrl = (env.NEX_TOKENDANCE_PUBLIC_BASE_URL ?? env.TOKENDANCE_PUBLIC_BASE_URL ?? "").trim().replace(/\/+$/, "") || undefined;
  let secret = (env.NEX_TOKENDANCE_INTERNAL_SECRET ?? env.TOKENDANCE_NEX_INTERNAL_SECRET ?? "").trim();
  const secretFile = (env.NEX_TOKENDANCE_INTERNAL_SECRET_FILE ?? env.TOKENDANCE_NEX_INTERNAL_SECRET_FILE ?? "").trim();
  if (!secret && secretFile && existsSync(secretFile)) {
    try {
      secret = readFileSync(secretFile, "utf8").trim();
    } catch {
      secret = "";
    }
  }
  if (!rawBase || !secret) return undefined;
  return { baseUrl: rawBase, connectHost, publicBaseUrl, internalSecret: secret };
}

async function requestViaConnectHost(
  targetUrl: string,
  connectHost: string,
  method: "GET" | "POST",
  headers: Record<string, string>,
  body: string | undefined,
  timeoutMs: number,
): Promise<{ ok: boolean; status: number; json(): Promise<unknown> }> {
  const parsed = new URL(targetUrl);
  const isHttps = parsed.protocol === "https:";
  const mod = isHttps ? https : http;
  const ipFamily = isIP(connectHost) === 6 ? 6 : 4;
  return await new Promise((resolve, reject) => {
    const req = mod.request(
      parsed,
      {
        method,
        headers,
        timeout: timeoutMs,
        ...(isHttps ? { servername: parsed.hostname } : {}),
        lookup: ((_hostname: string, options: unknown, cb: (...args: unknown[]) => void) => {
          if (typeof options === "function") {
            (options as (err: null, address: string, family: number) => void)(null, connectHost, ipFamily);
            return;
          }
          if (options && typeof options === "object" && "all" in options && (options as { all?: boolean }).all) {
            cb(null, [{ address: connectHost, family: ipFamily }]);
            return;
          }
          cb(null, connectHost, ipFamily);
        }) as http.RequestOptions["lookup"],
      },
      (res) => {
        const chunks: Buffer[] = [];
        res.on("data", (chunk: Buffer | string) => {
          chunks.push(typeof chunk === "string" ? Buffer.from(chunk) : chunk);
        });
        res.on("end", () => {
          const raw = Buffer.concat(chunks).toString("utf8");
          const status = res.statusCode ?? 0;
          resolve({
            ok: status >= 200 && status < 300,
            status,
            json: async () => JSON.parse(raw),
          });
        });
      },
    );
    req.on("timeout", () => {
      req.destroy(new Error(`TokenDance 内网请求超时 (${timeoutMs}ms)`));
    });
    req.on("error", reject);
    if (method === "POST" && body !== undefined) {
      req.write(body);
    }
    req.end();
  });
}

/** Resolves the workspace owner's authoritative nex_user subject ID from Core SQLite. */
export function resolveOwnerNexIdentity(store: CoreStore): OwnerNexIdentity | null {
  const row = store.get(
    `SELECT e.subject AS subject, u.display_name AS display_name
     FROM identity_provider p
     JOIN external_identities e ON e.id = p.external_identity_id
     LEFT JOIN users u ON u.id = e.user_id
     WHERE p.id = 1 AND p.connected = 1 AND e.status = 'active'`,
  );
  if (!row || typeof row.subject !== "string" || !row.subject.trim()) return null;
  const displayName = typeof row.display_name === "string" && row.display_name.trim() ? row.display_name.trim() : undefined;
  return { nexUserId: row.subject.trim(), displayName };
}

export function computeNexInternalSignature(
  secret: string,
  method: string,
  requestUri: string,
  timestamp: string,
  nexUserId: string,
  bodySha256Hex: string,
): string {
  const canonical = `${method.toUpperCase()}\n${requestUri}\n${timestamp}\n${nexUserId}\n${bodySha256Hex.toLowerCase()}`;
  return createHmac("sha256", secret).update(canonical).digest("hex");
}

function emptyMetric<T>(): CliStatsMetric<T> {
  return { value: null, coverage: "unavailable" };
}

function sanitizeAsciiHeader(value?: string): string | undefined {
  if (!value) return undefined;
  const cleaned = value.replace(/[^\x20-\x7e]/g, "").trim().slice(0, 80);
  return cleaned || undefined;
}

interface CacheEntry {
  expiresAt: number;
  value: unknown;
}

export class TokenDanceClient {
  private readonly cache = new Map<string, CacheEntry>();
  private readonly timeoutMs: number;
  private readonly cacheTtlMs: number;

  constructor(private readonly config?: TokenDanceConfig) {
    this.timeoutMs = config?.timeoutMs ?? DEFAULT_TIMEOUT_MS;
    this.cacheTtlMs = config?.cacheTtlMs ?? DEFAULT_CACHE_TTL_MS;
  }

  get configured(): boolean {
    return Boolean(this.config?.baseUrl && this.config?.internalSecret);
  }

  get baseUrl(): string {
    return this.config?.baseUrl ?? "";
  }

  private async requestJson<T>(
    method: "GET" | "POST",
    requestUri: string,
    identity: OwnerNexIdentity,
    body?: Record<string, unknown>,
    useCache = false,
  ): Promise<T> {
    if (!this.config) {
      throw new Error("TokenDance 统计服务未配置");
    }
    const cacheKey = `${identity.nexUserId}:${requestUri}`;
    if (useCache && method === "GET") {
      const hit = this.cache.get(cacheKey);
      if (hit && hit.expiresAt > Date.now()) {
        return hit.value as T;
      }
      if (hit) this.cache.delete(cacheKey);
    }

    const rawBody = body ? JSON.stringify(body) : "";
    const bodyHash = createHash("sha256").update(rawBody, "utf8").digest("hex");
    const timestamp = new Date().toISOString();
    const signature = computeNexInternalSignature(
      this.config.internalSecret,
      method,
      requestUri,
      timestamp,
      identity.nexUserId,
      bodyHash,
    );

    const headers: Record<string, string> = {
      Accept: "application/json",
      "X-Nex-User-Id": identity.nexUserId,
      "X-Nex-Timestamp": timestamp,
      "X-Nex-Signature": signature,
    };
    const asciiName = sanitizeAsciiHeader(identity.displayName);
    if (asciiName) headers["X-Nex-Display-Name"] = asciiName;
    if (body) headers["Content-Type"] = "application/json";

    const targetUrl = `${this.config.baseUrl}${requestUri}`;
    let response: { ok: boolean; status: number; json(): Promise<unknown> };
    if (this.config.connectHost) {
      response = await requestViaConnectHost(
        targetUrl,
        this.config.connectHost,
        method,
        headers,
        method === "POST" ? rawBody : undefined,
        this.timeoutMs,
      );
    } else {
      const init: RequestInit = {
        method,
        headers,
        signal: AbortSignal.timeout(this.timeoutMs),
      };
      if (method === "POST") init.body = rawBody;
      response = await fetch(targetUrl, init);
    }

    if (!response.ok) {
      let detail = `TokenDance API 返回 ${response.status}`;
      try {
        const errPayload = (await response.json()) as { error?: { message?: string }; message?: string };
        if (errPayload?.error?.message) detail = errPayload.error.message;
        else if (errPayload?.message) detail = errPayload.message;
      } catch {
        // Ignore non-JSON error bodies.
      }
      throw new TokenDanceHttpError(response.status, detail);
    }

    const parsed = (await response.json()) as T;
    if (useCache && method === "GET") {
      if (this.cache.size >= MAX_CACHE_ENTRIES) {
        const oldest = this.cache.keys().next().value;
        if (oldest !== undefined) this.cache.delete(oldest);
      }
      this.cache.set(cacheKey, { expiresAt: Date.now() + this.cacheTtlMs, value: parsed });
    }
    return parsed;
  }

  /** Mint a TokenDance collector session & registration grant for a standalone nex_bot device. */
  async bootstrapCollector(identity: OwnerNexIdentity, deviceLabel: string): Promise<CollectorBootstrapPayload> {
    if (!this.config) {
      throw new Error("TokenDance 统计服务未配置");
    }
    const res = await this.requestJson<{
      userId: string;
      sessionToken: string;
      grantToken: string;
      expiresAt: string;
    }>("POST", "/api/internal/nex/collector-bootstrap", identity, { deviceLabel }, false);

    return {
      apiBaseUrl: this.config.publicBaseUrl || this.config.baseUrl,
      sessionBearer: res.sessionToken,
      deviceGrantToken: res.grantToken,
      bindingStatusVersion: 1,
      expiresAt: res.expiresAt,
    };
  }

  private resolveInstallationId(params: StatsQueryParams, devices: CoreDeviceEntry[]): string | undefined {
    if (params.installationId) return params.installationId;
    if (!params.deviceId) return undefined;
    const match = devices.find((d) => d.id === params.deviceId);
    return match?.tokendanceInstallationId;
  }

  private buildQuery(params: StatsQueryParams, installationId?: string, extra?: Record<string, string | undefined>): string {
    const search = new URLSearchParams();
    const effectiveRange = extra?.range ?? params.range;
    if (effectiveRange === "90d" && !params.from && !params.to) {
      const { from, to } = beijingDateRangeDays(90);
      search.set("range", "custom");
      search.set("from", from);
      search.set("to", to);
    } else if (effectiveRange) {
      search.set("range", effectiveRange);
      if (params.from) search.set("from", params.from);
      if (params.to) search.set("to", params.to);
    } else {
      if (params.from) search.set("from", params.from);
      if (params.to) search.set("to", params.to);
    }
    if (params.agent) search.set("agent", params.agent);
    if (params.model) search.set("model", params.model);
    if (installationId) search.set("installationId", installationId);
    if (extra) {
      for (const [k, v] of Object.entries(extra)) {
        if (k === "range") continue;
        if (v !== undefined && v !== "") search.set(k, v);
      }
    }
    const qs = search.toString();
    return qs ? `?${qs}` : "";
  }

  async getOverview(
    identity: OwnerNexIdentity,
    params: StatsQueryParams,
    coreDevices: CoreDeviceEntry[],
  ): Promise<CliStatsOverviewResponse> {
    const period = params.range || "30d";
    if (!this.configured) {
      return {
        configured: false,
        period,
        calendar: [],
        devices: mapOnlyCoreDevices(coreDevices),
        availableAgents: [],
        availableModels: [],
      };
    }

    const installationId = this.resolveInstallationId(params, coreDevices);
    const baseQs = this.buildQuery(params, installationId);
    const tzQs = this.buildQuery(params, installationId, {
      tzOffsetMinutes: params.tzOffsetMinutes !== undefined ? String(params.tzOffsetMinutes) : undefined,
    });
    const calWindow = beijingDateRangeDays(180);
    const calQs = this.buildQuery(
      { ...params, range: "custom", from: calWindow.from, to: calWindow.to },
      installationId,
    );
    const trendQs = this.buildQuery(params, installationId, { mode: "structure" });
    const modelsQs = this.buildQuery({ ...params, model: undefined }, installationId);

    try {
      const [
        summaryRes,
        calendarRes,
        hourlyRes,
        filtersRes,
        trendsRes,
        agentsRes,
        modelsRes,
        skillsRes,
        devicesRes,
      ] = await Promise.all([
        this.requestJson<RawSummaryResponse>("GET", `/api/internal/nex/summary${baseQs}`, identity, undefined, true),
        this.requestJson<RawCalendarResponse>("GET", `/api/internal/nex/calendar${calQs}`, identity, undefined, true),
        this.requestJson<RawHourlyResponse>("GET", `/api/internal/nex/hourly-distribution${tzQs}`, identity, undefined, true),
        this.requestJson<RawFilterOptionsResponse>("GET", "/api/internal/nex/filter-options", identity, undefined, true),
        this.requestJson<RawTrendResponse>("GET", `/api/internal/nex/trends/tokens${trendQs}`, identity, undefined, true).catch(() => null),
        this.requestJson<RawBreakdownResponse>("GET", `/api/internal/nex/breakdowns/agents${baseQs}`, identity, undefined, true).catch(() => null),
        this.requestJson<RawBreakdownResponse>("GET", `/api/internal/nex/breakdowns/models${modelsQs}`, identity, undefined, true).catch(() => null),
        this.requestJson<RawSkillsResponse>("GET", `/api/internal/nex/skills${baseQs}`, identity, undefined, true).catch(() => null),
        this.requestJson<RawDevicesResponse>("GET", "/api/internal/nex/devices", identity, undefined, true).catch(() => null),
      ]);

      const rawHours = hourlyRes.hours ?? hourlyRes.buckets ?? [];
      const mergedDevices = mergeDevices(filtersRes.devices ?? [], coreDevices, devicesRes?.devices ?? []);
      return {
        configured: true,
        period: summaryRes.period ?? summaryRes.range?.key ?? period,
        range: normalizeRange(summaryRes.range),
        deviceId: params.deviceId,
        installationId,
        summary: normalizeSummary(summaryRes.metrics, calendarRes),
        ranking: normalizeRanking(summaryRes.ranking),
        sync: normalizeSync(summaryRes.sync, summaryRes.dataWatermarkAt),
        trendGranularity: trendsRes?.granularity,
        trendPoints: (trendsRes?.points ?? []).map(normalizeTrendPoint),
        agents: (agentsRes?.items ?? []).map(normalizeBreakdownItem),
        models: (modelsRes?.items ?? []).map(normalizeBreakdownItem),
        topSkills: (skillsRes?.skills ?? skillsRes?.items ?? []).slice(0, 6).map(normalizeSkillItem),
        calendar: (calendarRes.days ?? []).map((d) => ({
          date: d.date,
          totalTokens: parseIntLike(d.tokenTotal ?? d.totalTokens),
          activeTimeMs: parseIntLike(d.activeTimeMs),
          level: d.level ?? 0,
        })),
        hourlyDistribution: {
          peakHour: hourlyRes.peakHour ?? null,
          buckets: rawHours.map((b) => ({
            hour: b.hour,
            totalTokens: parseIntLike(b.tokenTotal ?? b.totalTokens),
            outputTokens: parseIntLike(b.outputTokens),
            requestCount: parseIntLike(b.requestCount),
            outputTps: normalizeMetricDecimal(b.outputTps),
          })),
        },
        devices: mergedDevices,
        availableAgents: (filtersRes.agents ?? []).map((a) => (typeof a === "string" ? a : a.id)),
        availableModels: (filtersRes.models ?? []).map((m) => (typeof m === "string" ? m : m.id)),
      };
    } catch (error) {
      return {
        configured: true,
        error: error instanceof Error ? error.message : "统计服务暂时不可用",
        period,
        calendar: [],
        devices: mapOnlyCoreDevices(coreDevices),
        availableAgents: [],
        availableModels: [],
      };
    }
  }

  async getModels(
    identity: OwnerNexIdentity,
    params: StatsQueryParams,
    coreDevices: CoreDeviceEntry[],
  ): Promise<CliStatsModelsResponse> {
    const period = params.range || "30d";
    const trendMode = params.mode || "by_model";
    if (!this.configured) {
      return {
        configured: false,
        period,
        models: [],
        agents: [],
        trendMode,
        seriesKeys: [],
        trendPoints: [],
      };
    }

    const installationId = this.resolveInstallationId(params, coreDevices);
    const qs = this.buildQuery(params, installationId);
    const trendQs = this.buildQuery(params, installationId, { mode: trendMode });

    try {
      const [modelsRes, agentsRes, trendsRes] = await Promise.all([
        this.requestJson<RawBreakdownResponse>("GET", `/api/internal/nex/breakdowns/models${qs}`, identity, undefined, true),
        this.requestJson<RawBreakdownResponse>("GET", `/api/internal/nex/breakdowns/agents${qs}`, identity, undefined, true),
        this.requestJson<RawTrendResponse>("GET", `/api/internal/nex/trends/tokens${trendQs}`, identity, undefined, true),
      ]);

      return {
        configured: true,
        period: modelsRes.period ?? modelsRes.range?.key ?? period,
        range: normalizeRange(modelsRes.range),
        models: (modelsRes.items ?? []).map(normalizeBreakdownItem),
        agents: (agentsRes.items ?? []).map(normalizeBreakdownItem),
        trendMode: trendsRes.mode ?? trendMode,
        seriesKeys: trendsRes.seriesKeys ?? [],
        trendPoints: (trendsRes.points ?? []).map(normalizeTrendPoint),
      };
    } catch (error) {
      return {
        configured: true,
        error: error instanceof Error ? error.message : "模型统计暂时不可用",
        period,
        models: [],
        agents: [],
        trendMode,
        seriesKeys: [],
        trendPoints: [],
      };
    }
  }

  async getSkills(
    identity: OwnerNexIdentity,
    params: StatsQueryParams,
    coreDevices: CoreDeviceEntry[],
  ): Promise<CliStatsSkillsResponse> {
    const period = params.range || "30d";
    if (!this.configured) {
      return { configured: false, period, items: [] };
    }
    const installationId = this.resolveInstallationId(params, coreDevices);
    const qs = this.buildQuery(params, installationId);
    try {
      const res = await this.requestJson<RawSkillsResponse>("GET", `/api/internal/nex/skills${qs}`, identity, undefined, true);
      const rawItems = res.skills ?? res.items ?? [];
      return {
        configured: true,
        period: res.period ?? res.range?.key ?? period,
        range: normalizeRange(res.range),
        items: rawItems.map(normalizeSkillItem),
      };
    } catch (error) {
      return {
        configured: true,
        error: error instanceof Error ? error.message : "Skill 统计暂时不可用",
        period,
        items: [],
      };
    }
  }

  async getActivity(
    identity: OwnerNexIdentity,
    params: StatsQueryParams,
    _coreDevices: CoreDeviceEntry[],
  ): Promise<CliStatsActivityResponse> {
    const period = params.range || "30d";
    if (!this.configured) {
      return { configured: false, period, items: [] };
    }
    const qs = this.buildQuery(params, undefined, {
      cursor: params.cursor,
      limit: params.limit ? String(params.limit) : "50",
    });
    try {
      const res = await this.requestJson<RawActivityResponse>("GET", `/api/internal/nex/activity${qs}`, identity, undefined, true);
      const rawItems = res.items ?? res.rows ?? [];
      const items: CliStatsActivityItem[] = rawItems.map((row) => ({
        date: row.date ?? row.occurredAt ?? "",
        agentId: row.agentId ?? "unknown",
        providerId: row.providerId ?? undefined,
        modelId: row.modelId ?? undefined,
        totalTokens: parseIntLike(row.tokenTotal ?? row.totalTokens),
        messageCount: row.messageCount !== undefined && row.messageCount !== null ? parseIntLike(row.messageCount) : undefined,
        activeDurationMs: row.activeDurationMs !== undefined && row.activeDurationMs !== null ? parseIntLike(row.activeDurationMs) : undefined,
        generatedCodeLines: parseIntLike(row.generatedCodeLines),
      }));
      return {
        configured: true,
        supported: true,
        period: res.range?.key ?? period,
        range: normalizeRange(res.range),
        items,
        nextCursor: res.nextCursor ?? null,
      };
    } catch (error) {
      if (error instanceof TokenDanceHttpError && error.status === 404) {
        return { configured: true, supported: false, period, items: [] };
      }
      return {
        configured: true,
        supported: true,
        error: error instanceof Error ? error.message : "活动明细暂时不可用",
        period,
        items: [],
      };
    }
  }

  async getQuotas(
    identity: OwnerNexIdentity,
    params: StatsQueryParams,
    coreDevices: CoreDeviceEntry[],
  ): Promise<CliStatsQuotasResponse> {
    if (!this.configured) {
      return { configured: false, devices: [] };
    }
    const installationId = this.resolveInstallationId(params, coreDevices);
    const qs = installationId ? `?installationId=${encodeURIComponent(installationId)}` : "";
    try {
      const res = await this.requestJson<RawQuotasResponse>("GET", `/api/internal/nex/quotas${qs}`, identity, undefined, true);
      const byInstallation = new Map<string, CoreDeviceEntry>();
      for (const dev of coreDevices) {
        if (dev.tokendanceInstallationId) {
          byInstallation.set(dev.tokendanceInstallationId, dev);
        }
      }
      const now = Date.now();
      const devices: CliStatsQuotaDeviceGroup[] = (res.devices ?? []).map((group) => {
        const coreDev = byInstallation.get(group.installationId);
        const rawAgents = group.quotas ?? group.agents ?? [];
        return {
          installationId: group.installationId,
          deviceId: coreDev?.id,
          deviceName: coreDev?.name ?? group.deviceName ?? undefined,
          osType: group.osType || coreDev?.platform || "unknown",
          online: coreDev?.online,
          agents: rawAgents.map((agent) => quotaSnapshot(agent, now)),
        };
      });
      return { configured: true, devices };
    } catch (error) {
      return {
        configured: true,
        error: error instanceof Error ? error.message : "配额数据暂时不可用",
        devices: [],
      };
    }
  }
}

// ── Raw upstream response shapes & normalizers ──────────────────────────────

type RawIntLike = number | string | { value?: string | number | null; supported?: boolean } | null | undefined;

interface RawMetricDecimal {
  value?: string | number | null;
  mean?: string | number | null;
  p50?: string | number | null;
  p99?: string | number | null;
  supported?: boolean;
  knownCount?: number;
  observedCount?: number;
  totalCount?: number;
  coverage?: string;
}

interface RawMetricCost {
  currency?: string | null;
  amount?: string | number | null;
  coverage?: string;
  supported?: boolean;
  pricedRequests?: number;
  totalRequests?: number;
}

interface RawTimeRange {
  key?: string;
  from: string;
  to: string;
}

interface RawSummaryMetrics {
  totalTokens?: RawIntLike;
  inputTokens?: RawIntLike;
  inputContextTokens?: RawIntLike;
  outputTokens?: RawIntLike;
  cacheReadTokens?: RawIntLike;
  cacheWriteTokens?: RawIntLike;
  reasoningTokens?: RawIntLike;
  cacheHitRate?: RawMetricDecimal;
  outputTps?: RawMetricDecimal;
  activeTimeMs?: RawIntLike;
  activeDurationMs?: RawIntLike;
  activeDays?: number;
  currentStreakDays?: number;
  longestStreakDays?: number;
  sessionCount?: RawIntLike;
  childSessionCount?: RawIntLike;
  modelRequestCount?: RawIntLike;
  messageCount?: RawIntLike;
  userMessageCount?: RawIntLike;
  toolCallCount?: RawIntLike;
  skillUseCount?: RawIntLike;
  codeAddedLines?: RawIntLike;
  codeRemovedLines?: RawIntLike;
  generatedCodeLines?: RawIntLike;
  tokensPerCodeLine?: RawMetricDecimal;
  codeFileTouchCount?: RawIntLike;
  estimatedCost?: RawMetricCost;
  estimatedCosts?: RawMetricCost[];
  estimatedSavings?: RawMetricCost[];
}

interface RawSummaryRanking {
  rank?: number | null;
  delta?: number | null;
  percentile?: number | null;
  visibility?: string;
}

interface RawSummarySync {
  lastCommittedAt?: string | null;
  pendingLocalCount?: number | null;
  status?: string;
}

interface RawSummaryResponse {
  period?: string;
  range?: RawTimeRange;
  metrics?: RawSummaryMetrics;
  ranking?: RawSummaryRanking;
  sync?: RawSummarySync;
  dataWatermarkAt?: string | null;
}

interface RawDeviceItem {
  installationId: string;
  deviceName?: string | null;
  osType: string;
  osVersion?: string | null;
  architecture?: string | null;
  collectorVersion?: string | null;
  installationStatus?: string | null;
  lastSeenAt?: string | null;
}

interface RawDevicesResponse {
  devices?: RawDeviceItem[];
}

interface RawActivityRow {
  date?: string;
  occurredAt?: string;
  agentId?: string;
  providerId?: string | null;
  modelId?: string | null;
  tokenTotal?: RawIntLike;
  totalTokens?: RawIntLike;
  messageCount?: RawIntLike;
  activeDurationMs?: RawIntLike;
  generatedCodeLines?: RawIntLike;
}

interface RawActivityResponse {
  range?: RawTimeRange;
  items?: RawActivityRow[];
  rows?: RawActivityRow[];
  nextCursor?: string | null;
}

interface RawCalendarResponse {
  currentStreak?: number;
  longestStreak?: number;
  totalActiveDays?: number;
  days?: Array<{ date: string; tokenTotal?: string | number; totalTokens?: number; activeTimeMs?: number; level?: number }>;
}

interface RawHourlyBucket {
  hour: number;
  tokenTotal?: string | number;
  totalTokens?: number;
  outputTokens?: string | number;
  requestCount?: string | number;
  outputTps?: RawMetricDecimal;
}

interface RawHourlyResponse {
  peakHour?: number | null;
  hours?: RawHourlyBucket[];
  buckets?: RawHourlyBucket[];
}

interface RawFilterOptionsResponse {
  agents?: Array<string | { id: string }>;
  models?: Array<string | { id: string }>;
  devices?: Array<{ installationId: string; deviceName?: string | null; osType: string; lastSeenAt?: string }>;
}

interface RawBreakdownItem {
  key?: string;
  label?: string;
  name?: string;
  tokenTotal?: string | number;
  totalTokens?: number;
  percentage?: number;
  share?: number;
  inputTokens?: RawIntLike;
  outputTokens?: RawIntLike;
  cacheReadTokens?: RawIntLike;
  cacheWriteTokens?: RawIntLike;
  reasoningTokens?: RawIntLike;
  requestCount?: RawIntLike;
  cacheHitRate?: RawMetricDecimal;
  outputTps?: RawMetricDecimal;
  estimatedCosts?: RawMetricCost[];
}

interface RawBreakdownResponse {
  period?: string;
  range?: RawTimeRange;
  items?: RawBreakdownItem[];
}

interface RawTrendPoint {
  date?: string;
  bucket?: string;
  tokenTotal?: string | number;
  totalTokens?: number;
  inputTokens?: RawIntLike;
  outputTokens?: RawIntLike;
  cacheReadTokens?: RawIntLike;
  cacheWriteTokens?: RawIntLike;
  reasoningTokens?: RawIntLike;
  cacheHitRate?: RawMetricDecimal;
  outputTps?: RawMetricDecimal;
  series?: Record<string, string | number>;
}

interface RawTrendResponse {
  mode?: string;
  granularity?: string;
  seriesKeys?: string[];
  points?: RawTrendPoint[];
}

interface RawSkillItem {
  skillId?: string;
  skillKey?: string;
  skillPublicName?: string;
  name?: string;
  useCount?: RawIntLike;
  activeDays?: number;
  previousDeltaPct?: number | null;
  successRate?: number | RawMetricDecimal | null;
  avgDurationMs?: RawMetricDecimal;
}

interface RawSkillsResponse {
  period?: string;
  range?: RawTimeRange;
  skills?: RawSkillItem[];
  items?: RawSkillItem[];
}

interface RawQuotaAgent {
  harnessId: string;
  observedAt: string | number;
  planName?: string | null;
  plan?: string | null;
  status: string;
  windows?: Array<{
    windowKey?: string;
    label?: string;
    provider?: string;
    usedPercent: number;
    windowMinutes: number;
    resetsAt?: number;
    burnRatePerHour?: number | null;
    projectedExhaustAt?: number | null;
    pace?: "idle" | "ok" | "tight" | "exhaust";
  }>;
}

interface RawQuotasResponse {
  devices?: Array<{
    installationId: string;
    deviceName?: string | null;
    osType?: string;
    quotas?: RawQuotaAgent[];
    agents?: RawQuotaAgent[];
  }>;
}

function quotaEpochMs(value: number | undefined): number | undefined {
  return typeof value === "number" && Number.isFinite(value) && value > 0 ? (value > 1e12 ? value : value * 1000) : undefined;
}

function quotaSnapshot(agent: RawQuotaAgent, now: number): CliStatsQuotaDeviceGroup["agents"][number] {
  const observed = typeof agent.observedAt === "number" ? quotaEpochMs(agent.observedAt) : Date.parse(agent.observedAt);
  const sampledAt = new Date(observed ?? NaN);
  const age = now - sampledAt.getTime();
  const reported = agent.windows ?? [];
  const windows = age >= 3 * 24 * 60 * 60_000 ? [] : reported.filter(window => (quotaEpochMs(window.resetsAt) ?? Infinity) > now);
  const expired = reported.length > 0 && windows.length === 0;
  const stale = windows.length > 0 && (!Number.isFinite(age) || age >= 30 * 60_000 || age < -5 * 60_000);
  return {
    harnessId: agent.harnessId,
    observedAt: Number.isFinite(age) ? sampledAt.toISOString() : "",
    plan: agent.planName ?? agent.plan ?? undefined,
    status: expired ? "expired" : stale ? "stale" : agent.status,
    windows: windows.map(w => ({
      label: w.label || w.windowKey || (w.windowMinutes === 300 ? "five_hour" : w.windowMinutes === 10080 ? "weekly" : `${w.windowMinutes}m`),
      provider: w.provider,
      usedPercent: w.usedPercent,
      windowMinutes: w.windowMinutes,
      resetsAt: w.resetsAt,
      burnRatePerHour: stale ? null : w.burnRatePerHour ?? null,
      projectedExhaustAt: stale ? null : w.projectedExhaustAt ?? null,
      pace: stale ? "idle" : w.pace ?? "idle",
    })),
  };
}

function beijingDateRangeDays(days: number): { from: string; to: string } {
  const offsetMs = 8 * 60 * 60 * 1000;
  const nowBj = new Date(Date.now() + offsetMs);
  const startBj = new Date(nowBj.getTime() - (Math.max(1, days) - 1) * 24 * 60 * 60 * 1000);
  const fmt = (d: Date) =>
    `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, "0")}-${String(d.getUTCDate()).padStart(2, "0")}`;
  return { from: fmt(startBj), to: fmt(nowBj) };
}

function normalizeRange(range?: RawTimeRange): { from: string; to: string } | undefined {
  if (!range?.from || !range?.to) return undefined;
  return { from: range.from, to: range.to };
}

function parseIntLike(raw: RawIntLike): number {
  if (raw === null || raw === undefined) return 0;
  if (typeof raw === "number") return Number.isFinite(raw) ? Math.trunc(raw) : 0;
  if (typeof raw === "string") {
    const parsed = Number(raw);
    return Number.isFinite(parsed) ? Math.trunc(parsed) : 0;
  }
  if (typeof raw === "object" && "value" in raw) {
    return parseIntLike(raw.value);
  }
  return 0;
}

function parseOptDecimal(raw: unknown): number | null {
  const num =
    typeof raw === "number"
      ? raw
      : typeof raw === "string" && raw.trim() !== ""
        ? Number(raw)
        : null;
  return num !== null && Number.isFinite(num) ? num : null;
}

function normalizeMetricDecimal(raw?: RawMetricDecimal | null): CliStatsMetric<number> {
  if (!raw) return emptyMetric();
  const value = parseOptDecimal(raw.value);
  const mean = parseOptDecimal(raw.mean);
  const p50 = parseOptDecimal(raw.p50);
  const p99 = parseOptDecimal(raw.p99);
  const covRaw = raw.coverage;
  const coverage: CliStatsMetric<number>["coverage"] =
    covRaw === "exact" || covRaw === "complete"
      ? "exact"
      : covRaw === "partial"
        ? "partial"
        : covRaw === "unsupported"
          ? "unsupported"
          : value !== null
            ? "exact"
            : "unavailable";
  return {
    value: value ?? p50 ?? mean,
    ...(mean !== null ? { mean } : {}),
    ...(p50 !== null ? { p50 } : {}),
    ...(p99 !== null ? { p99 } : {}),
    coverage,
    knownCount: raw.knownCount,
    totalCount: raw.totalCount ?? raw.observedCount,
  };
}

function normalizeCosts(list?: RawMetricCost[], single?: RawMetricCost): CliStatsSummary["estimatedCosts"] {
  const source = list?.length ? list : single ? [single] : [];
  const out = source
    .filter((c) => c.supported !== false && c.currency && c.amount !== null && c.amount !== undefined && String(c.amount) !== "")
    .map((c) => ({
      currency: String(c.currency),
      amount: String(c.amount),
      coverage:
        c.coverage ??
        (c.totalRequests && c.pricedRequests !== undefined
          ? c.pricedRequests >= c.totalRequests
            ? "exact"
            : "partial"
          : "exact"),
    }));
  return out.length ? out : undefined;
}

function normalizeRanking(r?: RawSummaryRanking): CliStatsRanking | undefined {
  if (!r) return undefined;
  return {
    rank: typeof r.rank === "number" ? r.rank : null,
    delta: typeof r.delta === "number" ? r.delta : null,
    percentile: typeof r.percentile === "number" ? r.percentile : null,
    visibility: r.visibility,
  };
}

function normalizeSync(s?: RawSummarySync, watermarkAt?: string | null): CliStatsSyncInfo | undefined {
  if (!s && !watermarkAt) return undefined;
  const lastCommittedAt = s?.lastCommittedAt ?? null;
  const pendingLocalCount = typeof s?.pendingLocalCount === "number" ? s.pendingLocalCount : null;
  const rawStatus = s?.status;
  const status: CliStatsSyncInfo["status"] =
    rawStatus === "healthy" || rawStatus === "warning"
      ? rawStatus
      : lastCommittedAt
        ? "healthy"
        : "unknown";
  return { lastCommittedAt, pendingLocalCount, status, watermarkAt: watermarkAt ?? null };
}

function normalizeSkillItem(item: RawSkillItem): CliStatsSkillItem {
  const skillKey = item.skillId ?? item.skillKey ?? "";
  const name = item.skillPublicName ?? item.name ?? skillKey;
  const successRate: CliStatsMetric<number> =
    typeof item.successRate === "number"
      ? { value: item.successRate > 1 ? item.successRate / 100 : item.successRate, coverage: "exact" }
      : normalizeMetricDecimal(item.successRate);
  return {
    skillKey,
    name,
    useCount: parseIntLike(item.useCount),
    activeDays: typeof item.activeDays === "number" ? item.activeDays : undefined,
    previousDeltaPct: typeof item.previousDeltaPct === "number" && Number.isFinite(item.previousDeltaPct) ? item.previousDeltaPct : null,
    successRate,
    avgDurationMs: normalizeMetricDecimal(item.avgDurationMs),
  };
}

function normalizeSummary(m?: RawSummaryMetrics, cal?: RawCalendarResponse): CliStatsSummary {
  const inputContextTokens = parseIntLike(m?.inputContextTokens ?? m?.inputTokens);
  const generatedCodeLines = parseIntLike(m?.generatedCodeLines);
  const codeAddedLines = parseIntLike(m?.codeAddedLines);
  return {
    totalTokens: parseIntLike(m?.totalTokens),
    inputTokens: parseIntLike(m?.inputTokens ?? m?.inputContextTokens),
    inputContextTokens,
    outputTokens: parseIntLike(m?.outputTokens),
    cacheReadTokens: parseIntLike(m?.cacheReadTokens),
    cacheWriteTokens: parseIntLike(m?.cacheWriteTokens),
    reasoningTokens: parseIntLike(m?.reasoningTokens),
    cacheHitRate: normalizeMetricDecimal(m?.cacheHitRate),
    outputTps: normalizeMetricDecimal(m?.outputTps),
    activeTimeMs: parseIntLike(m?.activeTimeMs ?? m?.activeDurationMs),
    activeDays: m?.activeDays ?? cal?.totalActiveDays ?? 0,
    currentStreakDays: m?.currentStreakDays ?? cal?.currentStreak ?? 0,
    longestStreakDays: m?.longestStreakDays ?? cal?.longestStreak ?? 0,
    sessionCount: parseIntLike(m?.sessionCount),
    childSessionCount: parseIntLike(m?.childSessionCount),
    modelRequestCount: parseIntLike(m?.modelRequestCount),
    messageCount: parseIntLike(m?.messageCount),
    userMessageCount: parseIntLike(m?.userMessageCount),
    toolCallCount: parseIntLike(m?.toolCallCount),
    skillUseCount: parseIntLike(m?.skillUseCount),
    codeAddedLines,
    codeRemovedLines: parseIntLike(m?.codeRemovedLines),
    generatedCodeLines: generatedCodeLines || codeAddedLines,
    tokensPerCodeLine: normalizeMetricDecimal(m?.tokensPerCodeLine),
    codeFileTouchCount: parseIntLike(m?.codeFileTouchCount),
    estimatedCosts: normalizeCosts(m?.estimatedCosts, m?.estimatedCost),
    estimatedSavings: normalizeCosts(m?.estimatedSavings),
  };
}

function normalizeBreakdownItem(item: RawBreakdownItem): CliStatsBreakdownItem {
  const key = item.key ?? "unknown";
  const share =
    typeof item.share === "number" && Number.isFinite(item.share)
      ? item.share
      : typeof item.percentage === "number" && Number.isFinite(item.percentage)
        ? item.percentage / 100
        : 0;
  return {
    key,
    name: item.name ?? item.label ?? key,
    totalTokens: parseIntLike(item.tokenTotal ?? item.totalTokens),
    inputTokens: parseIntLike(item.inputTokens),
    outputTokens: parseIntLike(item.outputTokens),
    cacheReadTokens: parseIntLike(item.cacheReadTokens),
    cacheWriteTokens: parseIntLike(item.cacheWriteTokens),
    reasoningTokens: parseIntLike(item.reasoningTokens),
    requestCount: parseIntLike(item.requestCount),
    share,
    cacheHitRate: normalizeMetricDecimal(item.cacheHitRate),
    outputTps: normalizeMetricDecimal(item.outputTps),
    estimatedCosts: normalizeCosts(item.estimatedCosts),
  };
}

function normalizeTrendPoint(point: RawTrendPoint): CliStatsTrendPoint {
  let series: Record<string, number> | undefined;
  if (point.series) {
    series = {};
    for (const [k, v] of Object.entries(point.series)) {
      series[k] = parseIntLike(v);
    }
  }
  return {
    bucket: point.date ?? point.bucket ?? "",
    totalTokens: parseIntLike(point.tokenTotal ?? point.totalTokens),
    inputTokens: parseIntLike(point.inputTokens),
    outputTokens: parseIntLike(point.outputTokens),
    cacheReadTokens: parseIntLike(point.cacheReadTokens),
    cacheWriteTokens: parseIntLike(point.cacheWriteTokens),
    reasoningTokens: parseIntLike(point.reasoningTokens),
    cacheHitRate: normalizeMetricDecimal(point.cacheHitRate),
    outputTps: normalizeMetricDecimal(point.outputTps),
    series,
  };
}

function mapOnlyCoreDevices(coreDevices: CoreDeviceEntry[]): CliStatsDeviceOption[] {
  return coreDevices
    .filter((d) => Boolean(d.tokendanceInstallationId))
    .map((d) => ({
      installationId: d.tokendanceInstallationId!,
      deviceId: d.id,
      deviceName: d.name,
      osType: d.platform,
      online: d.online,
      collectorOwner: d.collectorOwner,
    }));
}

function mergeDevices(
  tdDevices: Array<{ installationId: string; deviceName?: string | null; osType: string; lastSeenAt?: string }>,
  coreDevices: CoreDeviceEntry[],
  detailedDevices: RawDeviceItem[] = [],
): CliStatsDeviceOption[] {
  const byInst = new Map<string, CoreDeviceEntry>();
  for (const d of coreDevices) {
    if (d.tokendanceInstallationId) byInst.set(d.tokendanceInstallationId, d);
  }
  const detailByInst = new Map<string, RawDeviceItem>();
  for (const d of detailedDevices) {
    detailByInst.set(d.installationId, d);
  }
  const seen = new Set<string>();
  const out: CliStatsDeviceOption[] = [];
  const pushFromTd = (installationId: string, deviceName?: string | null, osType?: string, lastSeenAt?: string | null) => {
    if (seen.has(installationId)) return;
    seen.add(installationId);
    const core = byInst.get(installationId);
    const detail = detailByInst.get(installationId);
    out.push({
      installationId,
      deviceId: core?.id,
      deviceName: core?.name ?? detail?.deviceName ?? deviceName ?? undefined,
      osType: detail?.osType || osType || core?.platform || "unknown",
      osVersion: detail?.osVersion ?? undefined,
      architecture: detail?.architecture ?? undefined,
      collectorVersion: detail?.collectorVersion ?? undefined,
      installationStatus: detail?.installationStatus ?? undefined,
      online: core?.online,
      collectorOwner: core?.collectorOwner,
      lastSeenAt: detail?.lastSeenAt ?? lastSeenAt ?? undefined,
    });
  };
  for (const td of tdDevices) {
    pushFromTd(td.installationId, td.deviceName, td.osType, td.lastSeenAt);
  }
  for (const detail of detailedDevices) {
    pushFromTd(detail.installationId, detail.deviceName, detail.osType, detail.lastSeenAt);
  }
  for (const core of coreDevices) {
    if (core.tokendanceInstallationId && !seen.has(core.tokendanceInstallationId)) {
      out.push({
        installationId: core.tokendanceInstallationId,
        deviceId: core.id,
        deviceName: core.name,
        osType: core.platform,
        online: core.online,
        collectorOwner: core.collectorOwner,
      });
    }
  }
  return out;
}
