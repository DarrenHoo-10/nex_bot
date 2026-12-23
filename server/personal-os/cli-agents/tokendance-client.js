// Signed S2S client from nex_bot Core to TokenDance Server (`/api/internal/nex/*`).
// Handles HMAC-SHA256 authentication, 30s TTL caching for read queries, deviceId <->
// installationId enrichment, and graceful degradation when unconfigured or unreachable.
import { createHash, createHmac } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import http from "node:http";
import https from "node:https";
import { isIP } from "node:net";
import { quotaDeviceGroups } from "./quota-snapshots.ts";
const DEFAULT_TIMEOUT_MS = 8_000;
const DEFAULT_CACHE_TTL_MS = 30_000;
const MAX_CACHE_ENTRIES = 200;
class TokenDanceHttpError extends Error {
    status;
    constructor(status, message) {
        super(message);
        this.status = status;
    }
}
export function tokendanceConfigFromEnv(env = process.env) {
    const rawBase = (env.NEX_TOKENDANCE_API_BASE_URL ?? env.TOKENDANCE_API_BASE_URL ?? "").trim().replace(/\/+$/, "");
    const connectHost = (env.NEX_TOKENDANCE_CONNECT_HOST ?? env.TOKENDANCE_CONNECT_HOST ?? "").trim() || undefined;
    const publicBaseUrl = (env.NEX_TOKENDANCE_PUBLIC_BASE_URL ?? env.TOKENDANCE_PUBLIC_BASE_URL ?? "").trim().replace(/\/+$/, "") || undefined;
    let secret = (env.NEX_TOKENDANCE_INTERNAL_SECRET ?? env.TOKENDANCE_NEX_INTERNAL_SECRET ?? "").trim();
    const secretFile = (env.NEX_TOKENDANCE_INTERNAL_SECRET_FILE ?? env.TOKENDANCE_NEX_INTERNAL_SECRET_FILE ?? "").trim();
    if (!secret && secretFile && existsSync(secretFile)) {
        try {
            secret = readFileSync(secretFile, "utf8").trim();
        }
        catch {
            secret = "";
        }
    }
    if (!rawBase || !secret)
        return undefined;
    return { baseUrl: rawBase, connectHost, publicBaseUrl, internalSecret: secret };
}
async function requestViaConnectHost(targetUrl, connectHost, method, headers, body, timeoutMs) {
    const parsed = new URL(targetUrl);
    const isHttps = parsed.protocol === "https:";
    const mod = isHttps ? https : http;
    const ipFamily = isIP(connectHost) === 6 ? 6 : 4;
    return await new Promise((resolve, reject) => {
        const req = mod.request(parsed, {
            method,
            headers,
            timeout: timeoutMs,
            ...(isHttps ? { servername: parsed.hostname } : {}),
            lookup: ((_hostname, options, cb) => {
                if (typeof options === "function") {
                    options(null, connectHost, ipFamily);
                    return;
                }
                if (options && typeof options === "object" && "all" in options && options.all) {
                    cb(null, [{ address: connectHost, family: ipFamily }]);
                    return;
                }
                cb(null, connectHost, ipFamily);
            }),
        }, (res) => {
            const chunks = [];
            res.on("data", (chunk) => {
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
        });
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
export function resolveOwnerNexIdentity(store) {
    const row = store.get(`SELECT e.subject AS subject, u.display_name AS display_name
     FROM identity_provider p
     JOIN external_identities e ON e.id = p.external_identity_id
     LEFT JOIN users u ON u.id = e.user_id
     WHERE p.id = 1 AND p.connected = 1 AND e.status = 'active'`);
    if (!row || typeof row.subject !== "string" || !row.subject.trim())
        return null;
    const displayName = typeof row.display_name === "string" && row.display_name.trim() ? row.display_name.trim() : undefined;
    return { nexUserId: row.subject.trim(), displayName };
}
export function computeNexInternalSignature(secret, method, requestUri, timestamp, nexUserId, bodySha256Hex) {
    const canonical = `${method.toUpperCase()}\n${requestUri}\n${timestamp}\n${nexUserId}\n${bodySha256Hex.toLowerCase()}`;
    return createHmac("sha256", secret).update(canonical).digest("hex");
}
function emptyMetric() {
    return { value: null, coverage: "unavailable" };
}
function sanitizeAsciiHeader(value) {
    if (!value)
        return undefined;
    const cleaned = value.replace(/[^\x20-\x7e]/g, "").trim().slice(0, 80);
    return cleaned || undefined;
}
export class TokenDanceClient {
    config;
    cache = new Map();
    timeoutMs;
    cacheTtlMs;
    constructor(config) {
        this.config = config;
        this.timeoutMs = config?.timeoutMs ?? DEFAULT_TIMEOUT_MS;
        this.cacheTtlMs = config?.cacheTtlMs ?? DEFAULT_CACHE_TTL_MS;
    }
    get configured() {
        return Boolean(this.config?.baseUrl && this.config?.internalSecret);
    }
    get baseUrl() {
        return this.config?.baseUrl ?? "";
    }
    async requestJson(method, requestUri, identity, body, useCache = false) {
        if (!this.config) {
            throw new Error("TokenDance 统计服务未配置");
        }
        // Relative URLs such as ?range=today stay identical across Shanghai midnight.
        const cacheKey = `${identity.nexUserId}:${beijingDateRangeDays(1).to}:${requestUri}`;
        if (useCache && method === "GET") {
            const hit = this.cache.get(cacheKey);
            if (hit && hit.expiresAt > Date.now()) {
                return hit.value;
            }
            if (hit)
                this.cache.delete(cacheKey);
        }
        const rawBody = body ? JSON.stringify(body) : "";
        const bodyHash = createHash("sha256").update(rawBody, "utf8").digest("hex");
        const timestamp = new Date().toISOString();
        const signature = computeNexInternalSignature(this.config.internalSecret, method, requestUri, timestamp, identity.nexUserId, bodyHash);
        const headers = {
            Accept: "application/json",
            "X-Nex-User-Id": identity.nexUserId,
            "X-Nex-Timestamp": timestamp,
            "X-Nex-Signature": signature,
        };
        const asciiName = sanitizeAsciiHeader(identity.displayName);
        if (asciiName)
            headers["X-Nex-Display-Name"] = asciiName;
        if (body)
            headers["Content-Type"] = "application/json";
        const targetUrl = `${this.config.baseUrl}${requestUri}`;
        let response;
        if (this.config.connectHost) {
            response = await requestViaConnectHost(targetUrl, this.config.connectHost, method, headers, method === "POST" ? rawBody : undefined, this.timeoutMs);
        }
        else {
            const init = {
                method,
                headers,
                signal: AbortSignal.timeout(this.timeoutMs),
            };
            if (method === "POST")
                init.body = rawBody;
            response = await fetch(targetUrl, init);
        }
        if (!response.ok) {
            let detail = `TokenDance API 返回 ${response.status}`;
            try {
                const errPayload = (await response.json());
                if (errPayload?.error?.message)
                    detail = errPayload.error.message;
                else if (errPayload?.message)
                    detail = errPayload.message;
            }
            catch {
                // Ignore non-JSON error bodies.
            }
            throw new TokenDanceHttpError(response.status, detail);
        }
        const parsed = (await response.json());
        if (useCache && method === "GET") {
            if (this.cache.size >= MAX_CACHE_ENTRIES) {
                const oldest = this.cache.keys().next().value;
                if (oldest !== undefined)
                    this.cache.delete(oldest);
            }
            this.cache.set(cacheKey, { expiresAt: Date.now() + this.cacheTtlMs, value: parsed });
        }
        return parsed;
    }
    /** Mint a TokenDance collector session & registration grant for a standalone nex_bot device. */
    async bootstrapCollector(identity, deviceLabel) {
        if (!this.config) {
            throw new Error("TokenDance 统计服务未配置");
        }
        const res = await this.requestJson("POST", "/api/internal/nex/collector-bootstrap", identity, { deviceLabel }, false);
        return {
            apiBaseUrl: this.config.publicBaseUrl || this.config.baseUrl,
            sessionBearer: res.sessionToken,
            deviceGrantToken: res.grantToken,
            bindingStatusVersion: 1,
            expiresAt: res.expiresAt,
        };
    }
    resolveInstallationId(params, devices) {
        if (params.installationId)
            return params.installationId;
        if (!params.deviceId)
            return undefined;
        const match = devices.find((d) => d.id === params.deviceId);
        return match?.tokendanceInstallationId;
    }
    buildQuery(params, installationId, extra) {
        const search = new URLSearchParams();
        const effectiveRange = extra?.range ?? params.range;
        if ((effectiveRange === "today" || effectiveRange === "90d") && !params.from && !params.to) {
            const { from, to } = beijingDateRangeDays(effectiveRange === "today" ? 1 : 90);
            search.set("range", "custom");
            search.set("from", from);
            search.set("to", to);
        }
        else if (effectiveRange) {
            search.set("range", effectiveRange);
            if (params.from)
                search.set("from", params.from);
            if (params.to)
                search.set("to", params.to);
        }
        else {
            if (params.from)
                search.set("from", params.from);
            if (params.to)
                search.set("to", params.to);
        }
        if (params.agent)
            search.set("agent", params.agent);
        if (params.model)
            search.set("model", params.model);
        if (installationId)
            search.set("installationId", installationId);
        if (extra) {
            for (const [k, v] of Object.entries(extra)) {
                if (k === "range")
                    continue;
                if (v !== undefined && v !== "")
                    search.set(k, v);
            }
        }
        const qs = search.toString();
        return qs ? `?${qs}` : "";
    }
    async getOverview(identity, params, coreDevices) {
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
        const calQs = this.buildQuery({ ...params, range: "custom", from: calWindow.from, to: calWindow.to }, installationId);
        const trendQs = this.buildQuery(params, installationId, { mode: "structure" });
        const modelsQs = this.buildQuery({ ...params, model: undefined }, installationId);
        try {
            const [summaryRes, calendarRes, hourlyRes, filtersRes, trendsRes, agentsRes, modelsRes, skillsRes, devicesRes,] = await Promise.all([
                this.requestJson("GET", `/api/internal/nex/summary${baseQs}`, identity, undefined, true),
                this.requestJson("GET", `/api/internal/nex/calendar${calQs}`, identity, undefined, true),
                this.requestJson("GET", `/api/internal/nex/hourly-distribution${tzQs}`, identity, undefined, true),
                this.requestJson("GET", "/api/internal/nex/filter-options", identity, undefined, true),
                this.requestJson("GET", `/api/internal/nex/trends/tokens${trendQs}`, identity, undefined, true).catch(() => null),
                this.requestJson("GET", `/api/internal/nex/breakdowns/agents${baseQs}`, identity, undefined, true).catch(() => null),
                this.requestJson("GET", `/api/internal/nex/breakdowns/models${modelsQs}`, identity, undefined, true).catch(() => null),
                this.requestJson("GET", `/api/internal/nex/skills${baseQs}`, identity, undefined, true).catch(() => null),
                this.requestJson("GET", "/api/internal/nex/devices", identity, undefined, true).catch(() => null),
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
                trendUnavailable: !trendsRes,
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
        }
        catch (error) {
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
    async getModels(identity, params, coreDevices) {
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
                this.requestJson("GET", `/api/internal/nex/breakdowns/models${qs}`, identity, undefined, true),
                this.requestJson("GET", `/api/internal/nex/breakdowns/agents${qs}`, identity, undefined, true),
                this.requestJson("GET", `/api/internal/nex/trends/tokens${trendQs}`, identity, undefined, true),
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
        }
        catch (error) {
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
    async getSkills(identity, params, coreDevices) {
        const period = params.range || "30d";
        if (!this.configured) {
            return { configured: false, period, items: [] };
        }
        const installationId = this.resolveInstallationId(params, coreDevices);
        const qs = this.buildQuery(params, installationId);
        try {
            const res = await this.requestJson("GET", `/api/internal/nex/skills${qs}`, identity, undefined, true);
            const rawItems = res.skills ?? res.items ?? [];
            return {
                configured: true,
                period: res.period ?? res.range?.key ?? period,
                range: normalizeRange(res.range),
                items: rawItems.map(normalizeSkillItem),
            };
        }
        catch (error) {
            return {
                configured: true,
                error: error instanceof Error ? error.message : "Skill 统计暂时不可用",
                period,
                items: [],
            };
        }
    }
    async getActivity(identity, params, _coreDevices) {
        const period = params.range || "30d";
        if (!this.configured) {
            return { configured: false, period, items: [] };
        }
        const qs = this.buildQuery(params, undefined, {
            cursor: params.cursor,
            limit: params.limit ? String(params.limit) : "50",
        });
        try {
            const res = await this.requestJson("GET", `/api/internal/nex/activity${qs}`, identity, undefined, true);
            const rawItems = res.items ?? res.rows ?? [];
            const items = rawItems.map((row) => ({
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
        }
        catch (error) {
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
    async getQuotas(identity, params, coreDevices) {
        if (!this.configured) {
            return { configured: false, devices: [] };
        }
        const installationId = this.resolveInstallationId(params, coreDevices);
        if (params.deviceId && params.deviceId !== "all" && !installationId)
            return { configured: true, devices: [] };
        try {
            // Other devices belonging to this owner may have a newer reading for the selected account.
            const res = await this.requestJson("GET", "/api/internal/nex/quotas", identity, undefined, true);
            const selected = installationId === "all" ? undefined : installationId;
            return { configured: true, devices: quotaDeviceGroups(res.devices ?? [], coreDevices, selected, Date.now(), identity.nexUserId) };
        }
        catch (error) {
            return {
                configured: true,
                error: error instanceof Error ? error.message : "配额数据暂时不可用",
                devices: [],
            };
        }
    }
}
function beijingDateRangeDays(days) {
    const offsetMs = 8 * 60 * 60 * 1000;
    const nowBj = new Date(Date.now() + offsetMs);
    const startBj = new Date(nowBj.getTime() - (Math.max(1, days) - 1) * 24 * 60 * 60 * 1000);
    const fmt = (d) => `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, "0")}-${String(d.getUTCDate()).padStart(2, "0")}`;
    return { from: fmt(startBj), to: fmt(nowBj) };
}
function normalizeRange(range) {
    if (!range?.from || !range?.to)
        return undefined;
    return { from: range.from, to: range.to };
}
function parseIntLike(raw) {
    if (raw === null || raw === undefined)
        return 0;
    if (typeof raw === "number")
        return Number.isFinite(raw) ? Math.trunc(raw) : 0;
    if (typeof raw === "string") {
        const parsed = Number(raw);
        return Number.isFinite(parsed) ? Math.trunc(parsed) : 0;
    }
    if (typeof raw === "object" && "value" in raw) {
        return parseIntLike(raw.value);
    }
    return 0;
}
function parseOptDecimal(raw) {
    const num = typeof raw === "number"
        ? raw
        : typeof raw === "string" && raw.trim() !== ""
            ? Number(raw)
            : null;
    return num !== null && Number.isFinite(num) ? num : null;
}
function normalizeMetricDecimal(raw) {
    if (!raw)
        return emptyMetric();
    const value = parseOptDecimal(raw.value);
    const mean = parseOptDecimal(raw.mean);
    const p50 = parseOptDecimal(raw.p50);
    const p99 = parseOptDecimal(raw.p99);
    const covRaw = raw.coverage;
    const coverage = covRaw === "exact" || covRaw === "complete"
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
function normalizeCosts(list, single) {
    const source = list?.length ? list : single ? [single] : [];
    const out = source
        .filter((c) => c.supported !== false && c.currency && c.amount !== null && c.amount !== undefined && String(c.amount) !== "")
        .map((c) => ({
        currency: String(c.currency),
        amount: String(c.amount),
        coverage: c.coverage ??
            (c.totalRequests && c.pricedRequests !== undefined
                ? c.pricedRequests >= c.totalRequests
                    ? "exact"
                    : "partial"
                : "exact"),
    }));
    return out.length ? out : undefined;
}
function normalizeRanking(r) {
    if (!r)
        return undefined;
    return {
        rank: typeof r.rank === "number" ? r.rank : null,
        delta: typeof r.delta === "number" ? r.delta : null,
        percentile: typeof r.percentile === "number" ? r.percentile : null,
        visibility: r.visibility,
    };
}
function normalizeSync(s, watermarkAt) {
    if (!s && !watermarkAt)
        return undefined;
    const lastCommittedAt = s?.lastCommittedAt ?? null;
    const pendingLocalCount = typeof s?.pendingLocalCount === "number" ? s.pendingLocalCount : null;
    const rawStatus = s?.status;
    const status = rawStatus === "healthy" || rawStatus === "warning"
        ? rawStatus
        : lastCommittedAt
            ? "healthy"
            : "unknown";
    return { lastCommittedAt, pendingLocalCount, status, watermarkAt: watermarkAt ?? null };
}
function normalizeSkillItem(item) {
    const skillKey = item.skillId ?? item.skillKey ?? "";
    const name = item.skillPublicName ?? item.name ?? skillKey;
    const successRate = typeof item.successRate === "number"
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
function normalizeSummary(m, cal) {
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
function normalizeBreakdownItem(item) {
    const key = item.key ?? "unknown";
    const share = typeof item.share === "number" && Number.isFinite(item.share)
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
function normalizeTrendPoint(point) {
    let series;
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
function mapOnlyCoreDevices(coreDevices) {
    return coreDevices
        .filter((d) => Boolean(d.tokendanceInstallationId || d.collectorError))
        .map((d) => ({
        installationId: d.tokendanceInstallationId ?? d.id,
        deviceId: d.id,
        deviceName: d.name,
        osType: d.platform,
        online: d.online,
        collectorOwner: d.collectorOwner,
        ...(d.collectorError ? { collectorError: d.collectorError } : {}),
    }));
}
function mergeDevices(tdDevices, coreDevices, detailedDevices = []) {
    const byInst = new Map();
    for (const d of coreDevices) {
        if (d.tokendanceInstallationId)
            byInst.set(d.tokendanceInstallationId, d);
    }
    const detailByInst = new Map();
    for (const d of detailedDevices) {
        detailByInst.set(d.installationId, d);
    }
    const seen = new Set();
    const out = [];
    const pushFromTd = (installationId, deviceName, osType, lastSeenAt) => {
        if (seen.has(installationId))
            return;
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
            ...(core?.collectorError ? { collectorError: core.collectorError } : {}),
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
        const instId = core.tokendanceInstallationId ?? (core.collectorError ? core.id : undefined);
        if (instId && !seen.has(instId)) {
            seen.add(instId);
            out.push({
                installationId: instId,
                deviceId: core.id,
                deviceName: core.name,
                osType: core.platform,
                online: core.online,
                collectorOwner: core.collectorOwner,
                ...(core.collectorError ? { collectorError: core.collectorError } : {}),
            });
        }
    }
    return out;
}
