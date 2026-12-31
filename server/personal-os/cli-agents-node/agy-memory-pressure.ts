// Low-overhead cross-platform host memory pressure evaluation for AgyRuntime.
// Prefers externally supplied host telemetry (e.g. DeviceNode's existing 10s
// DeviceTelemetry) and falls back to non-blocking OS sampling only when
// evictable idle AGY sessions exist:
//   - macOS: async `/usr/bin/vm_stat` with Activity Monitor's "Memory Used"
//     formula (excluding reclaimable file-backed & purgeable cache; never
//     falling back to `os.freemem()` which misreports cached Macs as ~98% full).
//   - Windows: synchronous `os.totalmem()` / `os.freemem()` (libuv uses
//     GlobalMemoryStatusEx `ullAvailPhys`, zero subprocess overhead).
//   - Linux: async `/proc/meminfo` `MemAvailable:` with `os.freemem()` fallback.
import { execFile } from "node:child_process";
import { readFile } from "node:fs/promises";
import os from "node:os";
import { parseMacosVmStatUsedBytes } from "../host-memory.ts";

const MIB = 1024 * 1024;
const GIB = 1024 * MIB;
const MACOS_VM_STAT_TIMEOUT_MS = 1000;

export type AgyMemoryPressureLevel = "none" | "high" | "critical";

export interface AgyHostMemorySample {
  memUsedBytes: number;
  memTotalBytes: number;
  sampledAt?: number;
  /** Optional OS-native pressure hint; escalates the computed level if higher. */
  level?: AgyMemoryPressureLevel;
}

export interface AgyNormalizedMemorySample {
  memUsedBytes: number;
  memTotalBytes: number;
  memAvailableBytes: number;
  usedRatio: number;
  sampledAt: number;
  level: AgyMemoryPressureLevel;
}

export interface AgyMemoryPressureThresholds {
  /** Used ratio paired with `highAvailableBytes` to trigger `"high"` pressure. Default 0.88. */
  highUsedRatio?: number;
  /** Available-memory ceiling paired with `highUsedRatio`. Default 2.5 GiB. */
  highAvailableBytes?: number;
  /** Hard used ratio that triggers `"high"` even on large-RAM hosts. Default 0.92. */
  highHardUsedRatio?: number;
  /** Low-available floor paired with `lowAvailableMinRatio` for smaller-RAM hosts. Default 1.5 GiB. */
  lowAvailableFloorBytes?: number;
  /** Minimum used ratio before `lowAvailableFloorBytes` triggers `"high"`. Default 0.80. */
  lowAvailableMinRatio?: number;
  /** Used ratio paired with `criticalAvailableBytes` to trigger `"critical"` pressure. Default 0.93. */
  criticalUsedRatio?: number;
  /** Available-memory ceiling paired with `criticalUsedRatio`. Default 1.5 GiB. */
  criticalAvailableBytes?: number;
  /** Hard used ratio that triggers `"critical"` regardless of total RAM. Default 0.95. */
  criticalHardUsedRatio?: number;
  /** Low-available floor paired with `criticalLowMinRatio` for `"critical"`. Default 768 MiB. */
  criticalAvailableFloorBytes?: number;
  /** Minimum used ratio before `criticalAvailableFloorBytes` triggers `"critical"`. Default 0.85. */
  criticalLowMinRatio?: number;
}

export interface AgyMemoryPressureOptions {
  /** Background check interval while live idle sessions exist. Default 60_000 ms. */
  checkIntervalMs?: number;
  /** Recheck interval while pressure stays elevated and victims remain. Default 30_000 ms. */
  recheckIntervalMs?: number;
  /** Minimum cooldown between consecutive pressure evictions. Default 15_000 ms. */
  evictCooldownMs?: number;
  /** Maximum age of an externally reported host memory sample before re-sampling. Default 60_000 ms. */
  sampleTtlMs?: number;
  /** Minimum idle time before evicting an idle session under `"high"` pressure. Default 5 min. */
  highMinIdleMs?: number;
  /** Minimum idle time before evicting an idle session under `"critical"` pressure. Default 30 s. */
  criticalMinIdleMs?: number;
  /** Maximum idle sessions evicted per `"high"` pressure sweep. Default 1. */
  highMaxEvictPerSweep?: number;
  /** Maximum idle sessions evicted per `"critical"` pressure sweep. Default 2. */
  criticalMaxEvictPerSweep?: number;
  /** Pressure threshold overrides. */
  thresholds?: AgyMemoryPressureThresholds;
  /** Custom async/sync memory sampler (tests or host-provided telemetry). */
  sampleMemory?: () => Promise<AgyHostMemorySample | null | undefined> | AgyHostMemorySample | null | undefined;
  /** Optional observer called after an idle session is retired due to memory pressure. */
  onEvicted?: (info: {
    sessionId: string;
    level: AgyMemoryPressureLevel;
    idleMs: number;
    sample: AgyNormalizedMemorySample;
  }) => void;
}

export interface AgyResolvedMemoryPressureConfig {
  checkIntervalMs: number;
  recheckIntervalMs: number;
  evictCooldownMs: number;
  sampleTtlMs: number;
  highMinIdleMs: number;
  criticalMinIdleMs: number;
  highMaxEvictPerSweep: number;
  criticalMaxEvictPerSweep: number;
  thresholds: Required<AgyMemoryPressureThresholds>;
  sampleMemory?: AgyMemoryPressureOptions["sampleMemory"];
  onEvicted?: AgyMemoryPressureOptions["onEvicted"];
}

export interface AgyEvictionCandidate {
  id: string;
  idleSince: number;
  lastActivityAt: number;
  isWorker?: boolean;
  activityEpoch?: number;
}

export interface AgyHostMemorySamplerDeps {
  platform?: NodeJS.Platform;
  env?: NodeJS.ProcessEnv;
  now?: number;
  osMemory?: { totalmem: () => number; freemem: () => number };
  execVmStat?: () => Promise<string | null>;
  readProcMeminfo?: () => Promise<string | null>;
}

export const AGY_MEMORY_CHECK_INTERVAL_MS = 60_000;
export const AGY_MEMORY_RECHECK_INTERVAL_MS = 30_000;
export const AGY_MEMORY_EVICT_COOLDOWN_MS = 15_000;
export const AGY_MEMORY_SAMPLE_TTL_MS = 60_000;
export const AGY_MEMORY_HIGH_MIN_IDLE_MS = 5 * 60_000;
export const AGY_MEMORY_CRITICAL_MIN_IDLE_MS = 30_000;
export const AGY_MEMORY_HIGH_MAX_EVICT = 1;
export const AGY_MEMORY_CRITICAL_MAX_EVICT = 2;

export const AGY_MEMORY_DEFAULT_THRESHOLDS: Readonly<Required<AgyMemoryPressureThresholds>> = {
  highUsedRatio: 0.88,
  highAvailableBytes: Math.round(2.5 * GIB),
  highHardUsedRatio: 0.92,
  lowAvailableFloorBytes: Math.round(1.5 * GIB),
  lowAvailableMinRatio: 0.80,
  criticalUsedRatio: 0.93,
  criticalAvailableBytes: Math.round(1.5 * GIB),
  criticalHardUsedRatio: 0.95,
  criticalAvailableFloorBytes: 768 * MIB,
  criticalLowMinRatio: 0.85,
};

const LEVEL_RANK: Record<AgyMemoryPressureLevel, number> = {
  none: 0,
  high: 1,
  critical: 2,
};

function isPressureLevel(value: unknown): value is AgyMemoryPressureLevel {
  return value === "none" || value === "high" || value === "critical";
}

function maxPressureLevel(a: AgyMemoryPressureLevel, b: AgyMemoryPressureLevel): AgyMemoryPressureLevel {
  return LEVEL_RANK[b] > LEVEL_RANK[a] ? b : a;
}

function positiveMs(value: number | undefined, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) && value > 0 ? Math.trunc(value) : fallback;
}

function nonNegativeMs(value: number | undefined, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? Math.trunc(value) : fallback;
}

function ratioValue(value: number | undefined, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) && value > 0 && value <= 1 ? value : fallback;
}

function bytesValue(value: number | undefined, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? Math.round(value) : fallback;
}

export function resolveMemoryPressureConfig(
  options?: AgyMemoryPressureOptions | false,
): AgyResolvedMemoryPressureConfig | null {
  if (options === false) return null;
  const t = options?.thresholds;
  const highMinIdleMs = nonNegativeMs(options?.highMinIdleMs, AGY_MEMORY_HIGH_MIN_IDLE_MS);
  const criticalMinIdleMs = Math.min(
    highMinIdleMs,
    nonNegativeMs(options?.criticalMinIdleMs, AGY_MEMORY_CRITICAL_MIN_IDLE_MS),
  );
  return {
    checkIntervalMs: positiveMs(options?.checkIntervalMs, AGY_MEMORY_CHECK_INTERVAL_MS),
    recheckIntervalMs: positiveMs(options?.recheckIntervalMs, AGY_MEMORY_RECHECK_INTERVAL_MS),
    evictCooldownMs: nonNegativeMs(options?.evictCooldownMs, AGY_MEMORY_EVICT_COOLDOWN_MS),
    sampleTtlMs: positiveMs(options?.sampleTtlMs, AGY_MEMORY_SAMPLE_TTL_MS),
    highMinIdleMs,
    criticalMinIdleMs,
    highMaxEvictPerSweep: nonNegativeMs(options?.highMaxEvictPerSweep, AGY_MEMORY_HIGH_MAX_EVICT),
    criticalMaxEvictPerSweep: nonNegativeMs(options?.criticalMaxEvictPerSweep, AGY_MEMORY_CRITICAL_MAX_EVICT),
    thresholds: {
      highUsedRatio: ratioValue(t?.highUsedRatio, AGY_MEMORY_DEFAULT_THRESHOLDS.highUsedRatio),
      highAvailableBytes: bytesValue(t?.highAvailableBytes, AGY_MEMORY_DEFAULT_THRESHOLDS.highAvailableBytes),
      highHardUsedRatio: ratioValue(t?.highHardUsedRatio, AGY_MEMORY_DEFAULT_THRESHOLDS.highHardUsedRatio),
      lowAvailableFloorBytes: bytesValue(t?.lowAvailableFloorBytes, AGY_MEMORY_DEFAULT_THRESHOLDS.lowAvailableFloorBytes),
      lowAvailableMinRatio: ratioValue(t?.lowAvailableMinRatio, AGY_MEMORY_DEFAULT_THRESHOLDS.lowAvailableMinRatio),
      criticalUsedRatio: ratioValue(t?.criticalUsedRatio, AGY_MEMORY_DEFAULT_THRESHOLDS.criticalUsedRatio),
      criticalAvailableBytes: bytesValue(t?.criticalAvailableBytes, AGY_MEMORY_DEFAULT_THRESHOLDS.criticalAvailableBytes),
      criticalHardUsedRatio: ratioValue(t?.criticalHardUsedRatio, AGY_MEMORY_DEFAULT_THRESHOLDS.criticalHardUsedRatio),
      criticalAvailableFloorBytes: bytesValue(t?.criticalAvailableFloorBytes, AGY_MEMORY_DEFAULT_THRESHOLDS.criticalAvailableFloorBytes),
      criticalLowMinRatio: ratioValue(t?.criticalLowMinRatio, AGY_MEMORY_DEFAULT_THRESHOLDS.criticalLowMinRatio),
    },
    ...(options?.sampleMemory ? { sampleMemory: options.sampleMemory } : {}),
    ...(options?.onEvicted ? { onEvicted: options.onEvicted } : {}),
  };
}

export { parseMacosVmStatUsedBytes };

export function parseLinuxMeminfoSample(
  raw: string,
  fallbackTotalBytes: number,
): { memUsedBytes: number; memTotalBytes: number } | undefined {
  const totalMatch = /^MemTotal:\s+(\d+)\s+kB$/m.exec(raw);
  const availMatch = /^MemAvailable:\s+(\d+)\s+kB$/m.exec(raw);
  const totalBytes = totalMatch ? Number(totalMatch[1]) * 1024 : fallbackTotalBytes;
  if (!Number.isFinite(totalBytes) || totalBytes <= 0 || !availMatch) return undefined;
  const availBytes = Number(availMatch[1]) * 1024;
  if (!Number.isFinite(availBytes) || availBytes < 0) return undefined;
  const clampedAvail = Math.min(totalBytes, availBytes);
  return {
    memUsedBytes: Math.max(0, Math.round(totalBytes - clampedAvail)),
    memTotalBytes: Math.round(totalBytes),
  };
}

function defaultExecMacosVmStat(env?: NodeJS.ProcessEnv): Promise<string | null> {
  return new Promise((resolve) => {
    try {
      execFile(
        "/usr/bin/vm_stat",
        [],
        {
          encoding: "utf8",
          timeout: MACOS_VM_STAT_TIMEOUT_MS,
          maxBuffer: 256 * 1024,
          env: { ...(env ?? process.env), LC_ALL: "C" },
        },
        (err, stdout) => {
          resolve(err || typeof stdout !== "string" ? null : stdout);
        },
      );
    } catch {
      resolve(null);
    }
  });
}

async function defaultReadProcMeminfo(): Promise<string | null> {
  try {
    return await readFile("/proc/meminfo", "utf8");
  } catch {
    return null;
  }
}

export async function sampleHostMemory(deps: AgyHostMemorySamplerDeps = {}): Promise<AgyHostMemorySample | null> {
  const platform = deps.platform ?? process.platform;
  const now = deps.now ?? Date.now();
  const osMem = deps.osMemory ?? { totalmem: os.totalmem, freemem: os.freemem };
  const totalBytes = osMem.totalmem();
  if (!Number.isFinite(totalBytes) || totalBytes <= 0) return null;

  if (platform === "darwin") {
    const raw = await (deps.execVmStat ? deps.execVmStat() : defaultExecMacosVmStat(deps.env)).catch(() => null);
    if (!raw) return null;
    const usedBytes = parseMacosVmStatUsedBytes(raw, totalBytes);
    if (usedBytes === undefined) return null;
    return { memUsedBytes: usedBytes, memTotalBytes: Math.round(totalBytes), sampledAt: now };
  }

  if (platform === "linux") {
    const raw = await (deps.readProcMeminfo ? deps.readProcMeminfo() : defaultReadProcMeminfo()).catch(() => null);
    if (raw) {
      const parsed = parseLinuxMeminfoSample(raw, totalBytes);
      if (parsed) return { ...parsed, sampledAt: now };
    }
  }

  const freeBytes = osMem.freemem();
  if (!Number.isFinite(freeBytes) || freeBytes < 0) return null;
  const clampedFree = Math.min(totalBytes, freeBytes);
  return {
    memUsedBytes: Math.max(0, Math.round(totalBytes - clampedFree)),
    memTotalBytes: Math.round(totalBytes),
    sampledAt: now,
  };
}

export function evaluateMemoryPressure(
  sample: AgyHostMemorySample | null | undefined,
  now: number,
  thresholds: Required<AgyMemoryPressureThresholds> = AGY_MEMORY_DEFAULT_THRESHOLDS,
): AgyNormalizedMemorySample | null {
  if (!sample) return null;
  const total = sample.memTotalBytes;
  const rawUsed = sample.memUsedBytes;
  if (!Number.isFinite(total) || total <= 0 || !Number.isFinite(rawUsed) || rawUsed < 0) return null;
  const memTotalBytes = Math.round(total);
  const memUsedBytes = Math.max(0, Math.min(memTotalBytes, Math.round(rawUsed)));
  const memAvailableBytes = Math.max(0, memTotalBytes - memUsedBytes);
  const usedRatio = memUsedBytes / memTotalBytes;

  let computed: AgyMemoryPressureLevel = "none";
  if (
    usedRatio >= thresholds.criticalHardUsedRatio ||
    (usedRatio >= thresholds.criticalUsedRatio && memAvailableBytes <= thresholds.criticalAvailableBytes) ||
    (usedRatio >= thresholds.criticalLowMinRatio && memAvailableBytes <= thresholds.criticalAvailableFloorBytes)
  ) {
    computed = "critical";
  } else if (
    usedRatio >= thresholds.highHardUsedRatio ||
    (usedRatio >= thresholds.highUsedRatio && memAvailableBytes <= thresholds.highAvailableBytes) ||
    (usedRatio >= thresholds.lowAvailableMinRatio && memAvailableBytes <= thresholds.lowAvailableFloorBytes)
  ) {
    computed = "high";
  }

  const level = isPressureLevel(sample.level) ? maxPressureLevel(computed, sample.level) : computed;
  const sampledAt =
    typeof sample.sampledAt === "number" && Number.isFinite(sample.sampledAt) && sample.sampledAt >= 0
      ? sample.sampledAt
      : now;

  return {
    memUsedBytes,
    memTotalBytes,
    memAvailableBytes,
    usedRatio,
    sampledAt,
    level,
  };
}

export function selectPressureEvictionCandidates(
  candidates: readonly AgyEvictionCandidate[],
  level: AgyMemoryPressureLevel,
  now: number,
  policy: Pick<
    AgyResolvedMemoryPressureConfig,
    "highMinIdleMs" | "criticalMinIdleMs" | "highMaxEvictPerSweep" | "criticalMaxEvictPerSweep"
  >,
): AgyEvictionCandidate[] {
  if (level === "none" || candidates.length === 0) return [];
  const minIdleMs = level === "critical" ? policy.criticalMinIdleMs : policy.highMinIdleMs;
  const maxEvict = level === "critical" ? policy.criticalMaxEvictPerSweep : policy.highMaxEvictPerSweep;
  if (maxEvict <= 0) return [];
  // Include sessions below the idle floor when identifying the two most recent
  // conversations. Otherwise every sweep protects two *additional* old sessions.
  const warm = new Set(level === "high" ? candidates
    .filter(c => !c.isWorker)
    .sort((a, b) => b.lastActivityAt - a.lastActivityAt || b.idleSince - a.idleSince || b.id.localeCompare(a.id))
    .slice(0, 2).map(c => c.id) : []);
  return candidates
    .filter(c => !warm.has(c.id) && now - c.idleSince >= minIdleMs)
    .sort((a, b) => Number(!!b.isWorker) - Number(!!a.isWorker) ||
      a.idleSince - b.idleSince || a.lastActivityAt - b.lastActivityAt || a.id.localeCompare(b.id))
    .slice(0, maxEvict);
}
