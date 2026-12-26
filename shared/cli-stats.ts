// Shared contracts for NexAgent × TokenDance unified statistics and quota monitoring.
// Historical/aggregated metrics live in TokenDance; nex_bot Core proxies them via
// authenticated BFF routes and enriches device entries with Core device metadata.

export type CliStatsCoverage = "exact" | "partial" | "unavailable" | "unsupported";

export interface CliStatsMetric<T> {
  value: T | null;
  mean?: T | null;
  p50?: T | null;
  p99?: T | null;
  coverage: CliStatsCoverage;
  knownCount?: number;
  totalCount?: number;
}

export interface CliStatsEstimatedCost {
  currency: string;
  amount: string;
  coverage: string;
}

export interface CliStatsRange {
  from: string;
  to: string;
}

export interface CliStatsDeviceOption {
  installationId: string;
  deviceId?: string;
  deviceName?: string;
  osType: string;
  osVersion?: string;
  architecture?: string;
  collectorVersion?: string;
  installationStatus?: string;
  online?: boolean;
  collectorOwner?: "tokendance" | "nexbot" | "none";
  collectorError?: CollectorErrorCode;
  lastSeenAt?: string;
}

export interface CliStatsRanking {
  rank: number | null;
  delta: number | null;
  percentile?: number | null;
  visibility?: string;
}

export interface CliStatsSyncInfo {
  lastCommittedAt: string | null;
  pendingLocalCount: number | null;
  status: "healthy" | "warning" | "unknown";
  watermarkAt?: string | null;
}

export interface CliStatsSummary {
  totalTokens: number;
  inputTokens: number;
  inputContextTokens?: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  reasoningTokens: number;
  cacheHitRate: CliStatsMetric<number>;
  outputTps: CliStatsMetric<number>;
  activeTimeMs: number;
  activeDays: number;
  currentStreakDays: number;
  longestStreakDays: number;
  sessionCount: number;
  childSessionCount: number;
  modelRequestCount: number;
  messageCount?: number;
  userMessageCount?: number;
  toolCallCount: number;
  skillUseCount: number;
  codeAddedLines: number;
  codeRemovedLines: number;
  generatedCodeLines?: number;
  tokensPerCodeLine?: CliStatsMetric<number>;
  codeFileTouchCount: number;
  estimatedCosts?: CliStatsEstimatedCost[];
  estimatedSavings?: CliStatsEstimatedCost[];
}

export interface CliStatsCalendarDay {
  date: string;
  totalTokens: number;
  activeTimeMs: number;
  level: number;
}

export interface CliStatsHourlyBucket {
  hour: number;
  totalTokens: number;
  outputTokens: number;
  requestCount: number;
  outputTps: CliStatsMetric<number>;
}

export interface CliStatsHourlyDistribution {
  peakHour: number | null;
  buckets: CliStatsHourlyBucket[];
}

export interface CliStatsOverviewResponse {
  configured: boolean;
  error?: string;
  period: string;
  range?: CliStatsRange;
  deviceId?: string;
  installationId?: string;
  summary?: CliStatsSummary;
  ranking?: CliStatsRanking;
  sync?: CliStatsSyncInfo;
  trendGranularity?: string;
  /** A failed optional trend request is not a period of zero usage. */
  trendUnavailable?: boolean;
  trendPoints?: CliStatsTrendPoint[];
  agents?: CliStatsBreakdownItem[];
  models?: CliStatsBreakdownItem[];
  topSkills?: CliStatsSkillItem[];
  calendar: CliStatsCalendarDay[];
  hourlyDistribution?: CliStatsHourlyDistribution;
  devices: CliStatsDeviceOption[];
  availableAgents: string[];
  availableModels: string[];
}

export interface CliStatsBreakdownItem {
  key: string;
  name: string;
  totalTokens: number;
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  reasoningTokens: number;
  requestCount: number;
  share: number;
  cacheHitRate: CliStatsMetric<number>;
  outputTps: CliStatsMetric<number>;
  estimatedCosts?: CliStatsEstimatedCost[];
}

export interface CliStatsTrendPoint {
  bucket: string;
  totalTokens: number;
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens?: number;
  reasoningTokens?: number;
  cacheHitRate: CliStatsMetric<number>;
  outputTps: CliStatsMetric<number>;
  series?: Record<string, number>;
}

export interface CliStatsModelsResponse {
  configured: boolean;
  error?: string;
  period: string;
  range?: CliStatsRange;
  models: CliStatsBreakdownItem[];
  agents: CliStatsBreakdownItem[];
  trendMode: string;
  seriesKeys: string[];
  trendPoints: CliStatsTrendPoint[];
}

export interface CliStatsSkillItem {
  skillKey: string;
  name: string;
  useCount: number;
  activeDays?: number;
  previousDeltaPct?: number | null;
  successRate: CliStatsMetric<number>;
  avgDurationMs: CliStatsMetric<number>;
}

export interface CliStatsSkillsResponse {
  configured: boolean;
  error?: string;
  period: string;
  range?: CliStatsRange;
  items: CliStatsSkillItem[];
}

export interface CliStatsActivityItem {
  date: string;
  agentId: string;
  providerId?: string;
  modelId?: string;
  totalTokens: number;
  messageCount?: number;
  activeDurationMs?: number;
  generatedCodeLines: number;
}

export interface CliStatsActivityResponse {
  configured: boolean;
  supported?: boolean;
  error?: string;
  period: string;
  range?: CliStatsRange;
  items: CliStatsActivityItem[];
  nextCursor?: string | null;
}

export type CliStatsQuotaPace = "idle" | "ok" | "tight" | "exhaust";

export function isFreshQuotaSample(observed: number, now: number): boolean {
  const age = now - observed;
  return age >= -5 * 60_000 && age < 30 * 60_000;
}

export interface CliStatsQuotaWindow {
  label: string;
  provider?: string;
  usedPercent: number;
  windowMinutes: number;
  resetsAt?: number;
  burnRatePerHour?: number | null;
  projectedExhaustAt?: number | null;
  pace: CliStatsQuotaPace;
  /** Used share compared with elapsed share of a fresh, already-started window. */
  cyclePace?: "ahead" | "behind";
}

export interface CliStatsQuotaSource {
  installationId: string;
  deviceId?: string;
  deviceName?: string;
}

export interface CliStatsQuotaAgent {
  /** Owner-scoped display identifier for an authenticated allowance, stable across source devices and resets. */
  accountId?: string;
  harnessId: string;
  observedAt: string;
  plan?: string;
  status: string;
  windows: CliStatsQuotaWindow[];
  /** Verified reports for one account, newest source first. */
  sources?: CliStatsQuotaSource[];
}

export interface CliStatsQuotaDeviceGroup {
  installationId: string;
  deviceId?: string;
  deviceName?: string;
  osType: string;
  online?: boolean;
  agents: CliStatsQuotaAgent[];
}

export interface CliStatsQuotasResponse {
  configured: boolean;
  error?: string;
  devices: CliStatsQuotaDeviceGroup[];
}

export function quotaHarnessId(id: string): string {
  switch (id.toLowerCase()) {
    case "agy": case "antigravity-cli": return "antigravity";
    case "claude": return "claude-code";
    case "codex-cli": return "codex";
    case "pi-coding-agent": return "pi";
    case "z-code": return "zcode";
    default: return id.toLowerCase();
  }
}

export interface CliStatsQuotaAccount {
  id: string;
  agent: CliStatsQuotaAgent;
  sources: CliStatsQuotaSource[];
}

interface CliStatsQuotaHarness {
  harnessId: string;
  accounts: CliStatsQuotaAccount[];
  latestUnread?: CliStatsQuotaAgent;
}

export function quotaHarnessAccounts(devices: CliStatsQuotaDeviceGroup[]): CliStatsQuotaHarness[] {
  const groups = new Map<string, CliStatsQuotaHarness>();
  for (const { installationId, deviceId, deviceName, agents } of devices) {
    for (const agent of agents) {
      const harnessId = quotaHarnessId(agent.harnessId);
      const group: CliStatsQuotaHarness = groups.get(harnessId) ?? { harnessId, accounts: [] };
      groups.set(harnessId, group);
      if (!agent.accountId && !agent.windows.length && !["unlimited", "no_quota"].includes(agent.status)) {
        if (!group.latestUnread || (Date.parse(agent.observedAt) || 0) > (Date.parse(group.latestUnread.observedAt) || 0)) {
          group.latestUnread = agent.status === "ok" || agent.status === "ready" ? { ...agent, status: "unavailable" } : agent;
        }
        continue;
      }
      const provider = harnessId === "zcode" || harnessId === "pi" ? agent.windows[0]?.provider : undefined;
      const id = agent.accountId ?? JSON.stringify([installationId, harnessId, provider]);
      const sources = agent.sources?.length ? agent.sources : [{ installationId, deviceId, deviceName }];
      group.accounts.push({ id, agent, sources });
    }
  }
  for (const { accounts } of groups.values()) {
    accounts.sort((a, b) => Number(!!b.agent.accountId) - Number(!!a.agent.accountId) || a.id.localeCompare(b.id));
  }
  return [...groups.values()].sort((a, b) => a.harnessId.localeCompare(b.harnessId));
}

export interface CollectorBootstrapPayload {
  apiBaseUrl: string;
  sessionBearer: string;
  deviceGrantToken?: string;
  bindingStatusVersion: number;
  expiresAt: string;
}

export type CollectorOwnerMode = "tokendance" | "nexbot" | "none";

export const COLLECTOR_ERROR_CODES = [
  "lock_held",
  "register_conflict",
  "register_unauthorized",
  "bootstrap_failed",
  "crashed",
] as const;

export type CollectorErrorCode = (typeof COLLECTOR_ERROR_CODES)[number];

export function isCollectorErrorCode(value: unknown): value is CollectorErrorCode {
  return typeof value === "string" && (COLLECTOR_ERROR_CODES as readonly string[]).includes(value);
}
