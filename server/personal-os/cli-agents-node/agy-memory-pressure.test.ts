import { describe, expect, it, vi } from "vitest";
import {
  AGY_MEMORY_CHECK_INTERVAL_MS,
  AGY_MEMORY_CRITICAL_MAX_EVICT,
  AGY_MEMORY_CRITICAL_MIN_IDLE_MS,
  AGY_MEMORY_EVICT_COOLDOWN_MS,
  AGY_MEMORY_HIGH_MAX_EVICT,
  AGY_MEMORY_HIGH_MIN_IDLE_MS,
  AGY_MEMORY_RECHECK_INTERVAL_MS,
  AGY_MEMORY_SAMPLE_TTL_MS,
  evaluateMemoryPressure,
  parseLinuxMeminfoSample,
  parseMacosVmStatUsedBytes,
  resolveMemoryPressureConfig,
  sampleHostMemory,
  selectPressureEvictionCandidates,
} from "./agy-memory-pressure.ts";

const MIB = 1024 * 1024;
const GIB = 1024 * MIB;

describe("agy-memory-pressure parsing & cross-platform sampling", () => {
  it("parses macOS vm_stat matching Activity Monitor and excludes reclaimable Cached Files", () => {
    const total16G = 16 * GIB;
    const armVmStat = [
      "Mach Virtual Memory Statistics: (page size of 16384 bytes)",
      "Pages free:                               11800.",
      "Pages active:                            320000.",
      "Pages inactive:                          300000.",
      "Pages wired down:                        140902.",
      "Pages purgeable:                          16384.",
      "File-backed pages:                       177000.",
      "Anonymous pages:                         490177.",
      "Pages occupied by compressor:            188744.",
    ].join("\n");

    const armUsed = parseMacosVmStatUsedBytes(armVmStat, total16G);
    expect(armUsed).toBe((490177 - 16384 + 140902 + 188744) * 16384);
    expect(evaluateMemoryPressure({ memUsedBytes: armUsed!, memTotalBytes: total16G }, 1000)?.level).toBe("none");

    const intelVmStat = [
      "Mach Virtual Memory Statistics: (page size of 4096 bytes)",
      "Pages wired down:                        500000.",
      "Pages purgeable:                          50000.",
      "Anonymous pages:                        1050000.",
      "Pages occupied by compressor:            250000.",
    ].join("\n");
    expect(parseMacosVmStatUsedBytes(intelVmStat, total16G)).toBe((1050000 - 50000 + 500000 + 250000) * 4096);

    const legacyVmStat = [
      "Mach Virtual Memory Statistics: (page size of 4096 bytes)",
      "Pages active:                           1000000.",
      "Pages wired down:                        200000.",
      "Pages occupied by compressor:            100000.",
    ].join("\n");
    expect(parseMacosVmStatUsedBytes(legacyVmStat, total16G)).toBe(1300000 * 4096);
    expect(parseMacosVmStatUsedBytes(legacyVmStat, 1024)).toBe(1024);
    expect(parseMacosVmStatUsedBytes("malformed output", total16G)).toBeUndefined();
    expect(parseMacosVmStatUsedBytes(armVmStat, 0)).toBeUndefined();
  });

  it("parses Linux /proc/meminfo using MemAvailable instead of raw free pages", () => {
    const raw = [
      "MemTotal:       16777216 kB",
      "MemFree:          131072 kB",
      "MemAvailable:    4194304 kB",
      "Cached:          4063232 kB",
    ].join("\n");
    expect(parseLinuxMeminfoSample(raw, 8 * GIB)).toEqual({
      memUsedBytes: (16777216 - 4194304) * 1024,
      memTotalBytes: 16777216 * 1024,
    });
    expect(parseLinuxMeminfoSample("MemTotal: 16777216 kB\nMemFree: 1000 kB\n", 16 * GIB)).toBeUndefined();
  });

  it("samples macOS via vm_stat without falling back to os.freemem on failure", async () => {
    const total16G = 16 * GIB;
    const freemem = vi.fn(() => 64 * MIB);
    const execVmStat = vi.fn(async () => [
      "Mach Virtual Memory Statistics: (page size of 16384 bytes)",
      "Pages wired down:                        150000.",
      "Pages purgeable:                          10000.",
      "Anonymous pages:                         400000.",
      "Pages occupied by compressor:            120000.",
    ].join("\n"));

    const ok = await sampleHostMemory({
      platform: "darwin",
      now: 1234,
      osMemory: { totalmem: () => total16G, freemem },
      execVmStat,
    });
    expect(ok).toEqual({
      memUsedBytes: (400000 - 10000 + 150000 + 120000) * 16384,
      memTotalBytes: total16G,
      sampledAt: 1234,
    });
    expect(freemem).not.toHaveBeenCalled();

    // If vm_stat fails on macOS, fail safe (null) rather than using os.freemem().
    const failed = await sampleHostMemory({
      platform: "darwin",
      now: 1234,
      osMemory: { totalmem: () => total16G, freemem },
      execVmStat: async () => null,
    });
    expect(failed).toBeNull();
    expect(freemem).not.toHaveBeenCalled();
  });

  it("samples Windows via os.totalmem/os.freemem without spawning subprocesses", async () => {
    const execVmStat = vi.fn(async () => null);
    const readProcMeminfo = vi.fn(async () => null);
    const sample = await sampleHostMemory({
      platform: "win32",
      now: 5678,
      osMemory: { totalmem: () => 16 * GIB, freemem: () => 2 * GIB },
      execVmStat,
      readProcMeminfo,
    });
    expect(sample).toEqual({
      memUsedBytes: 14 * GIB,
      memTotalBytes: 16 * GIB,
      sampledAt: 5678,
    });
    expect(execVmStat).not.toHaveBeenCalled();
    expect(readProcMeminfo).not.toHaveBeenCalled();

    expect(
      await sampleHostMemory({
        platform: "win32",
        osMemory: { totalmem: () => 0, freemem: () => 0 },
      }),
    ).toBeNull();
  });

  it("samples Linux via /proc/meminfo and falls back to os.freemem when unavailable", async () => {
    const fromProc = await sampleHostMemory({
      platform: "linux",
      now: 9000,
      osMemory: { totalmem: () => 16 * GIB, freemem: () => 128 * MIB },
      readProcMeminfo: async () => "MemTotal: 16777216 kB\nMemAvailable: 5242880 kB\n",
    });
    expect(fromProc).toEqual({
      memUsedBytes: (16777216 - 5242880) * 1024,
      memTotalBytes: 16777216 * 1024,
      sampledAt: 9000,
    });

    const fallback = await sampleHostMemory({
      platform: "linux",
      now: 9001,
      osMemory: { totalmem: () => 8 * GIB, freemem: () => 2 * GIB },
      readProcMeminfo: async () => null,
    });
    expect(fallback).toEqual({
      memUsedBytes: 6 * GIB,
      memTotalBytes: 8 * GIB,
      sampledAt: 9001,
    });
  });
});

describe("agy-memory-pressure classification & LRU selection", () => {
  it("classifies pressure consistently across 8 GiB, 16 GiB, 32 GiB, and 64 GiB hosts", () => {
    // 8 GiB host
    expect(evaluateMemoryPressure({ memUsedBytes: 6 * GIB, memTotalBytes: 8 * GIB }, 1)?.level).toBe("none");
    expect(evaluateMemoryPressure({ memUsedBytes: Math.round(6.6 * GIB), memTotalBytes: 8 * GIB }, 1)?.level).toBe("high");
    expect(evaluateMemoryPressure({ memUsedBytes: Math.round(7.3 * GIB), memTotalBytes: 8 * GIB }, 1)?.level).toBe("critical");

    // 16 GiB host (healthy Mac at 85% with 2.4 GiB available stays "none")
    expect(evaluateMemoryPressure({ memUsedBytes: Math.round(13.6 * GIB), memTotalBytes: 16 * GIB }, 1)?.level).toBe("none");
    expect(evaluateMemoryPressure({ memUsedBytes: Math.round(14.2 * GIB), memTotalBytes: 16 * GIB }, 1)?.level).toBe("high");
    expect(evaluateMemoryPressure({ memUsedBytes: Math.round(15.0 * GIB), memTotalBytes: 16 * GIB }, 1)?.level).toBe("critical");

    // 32 GiB / 64 GiB host (plenty of available RAM at 88-90% stays "none")
    expect(evaluateMemoryPressure({ memUsedBytes: Math.round(28.0 * GIB), memTotalBytes: 32 * GIB }, 1)?.level).toBe("none");
    expect(evaluateMemoryPressure({ memUsedBytes: Math.round(57.5 * GIB), memTotalBytes: 64 * GIB }, 1)?.level).toBe("none");
    expect(evaluateMemoryPressure({ memUsedBytes: Math.round(59.5 * GIB), memTotalBytes: 64 * GIB }, 1)?.level).toBe("high");
    expect(evaluateMemoryPressure({ memUsedBytes: Math.round(61.5 * GIB), memTotalBytes: 64 * GIB }, 1)?.level).toBe("critical");

    // Explicit OS pressure hint escalates level; invalid inputs fail safe to null.
    expect(evaluateMemoryPressure({ memUsedBytes: 4 * GIB, memTotalBytes: 16 * GIB, level: "high" }, 1)?.level).toBe("high");
    expect(evaluateMemoryPressure({ memUsedBytes: 20 * GIB, memTotalBytes: 16 * GIB }, 1)?.level).toBe("critical");
    expect(evaluateMemoryPressure({ memUsedBytes: -1, memTotalBytes: 16 * GIB }, 1)).toBeNull();
    expect(evaluateMemoryPressure({ memUsedBytes: 1, memTotalBytes: 0 }, 1)).toBeNull();
    expect(evaluateMemoryPressure({ memUsedBytes: Number.NaN, memTotalBytes: 16 * GIB }, 1)).toBeNull();
  });

  it("selects oldest LRU candidates respecting high/critical idle floors and per-sweep caps", () => {
    const now = 60 * 60_000;
    const policy = {
      highMinIdleMs: AGY_MEMORY_HIGH_MIN_IDLE_MS,
      criticalMinIdleMs: AGY_MEMORY_CRITICAL_MIN_IDLE_MS,
      highMaxEvictPerSweep: AGY_MEMORY_HIGH_MAX_EVICT,
      criticalMaxEvictPerSweep: AGY_MEMORY_CRITICAL_MAX_EVICT,
    };
    const candidates = [
      { id: "recent-10s", idleSince: now - 10_000, lastActivityAt: now - 10_000 },
      { id: "warm-2m", idleSince: now - 2 * 60_000, lastActivityAt: now - 2 * 60_000 },
      { id: "old-10m-b", idleSince: now - 10 * 60_000, lastActivityAt: now - 10 * 60_000 },
      { id: "old-10m-a", idleSince: now - 10 * 60_000, lastActivityAt: now - 10 * 60_000 },
      { id: "oldest-25m", idleSince: now - 25 * 60_000, lastActivityAt: now - 25 * 60_000 },
    ];

    expect(selectPressureEvictionCandidates(candidates, "none", now, policy)).toEqual([]);
    expect(selectPressureEvictionCandidates(candidates, "high", now, policy).map((c) => c.id)).toEqual(["oldest-25m"]);
    expect(selectPressureEvictionCandidates(candidates, "critical", now, policy).map((c) => c.id)).toEqual([
      "oldest-25m",
      "old-10m-a",
    ]);

    // When only <5m sessions remain, "high" preserves the <5m fast path while "critical" reclaims >=30s only.
    const onlyRecent = candidates.slice(0, 2);
    expect(selectPressureEvictionCandidates(onlyRecent, "high", now, policy)).toEqual([]);
    expect(selectPressureEvictionCandidates(onlyRecent, "critical", now, policy).map((c) => c.id)).toEqual(["warm-2m"]);
  });

  it("prioritizes idle workers and counts very recent conversations in the two warm slots", () => {
    const now = 60 * 60_000;
    const policy = { highMinIdleMs: 300_000, criticalMinIdleMs: 30_000, highMaxEvictPerSweep: 4, criticalMaxEvictPerSweep: 4 };
    const at = (id: string, age: number, isWorker = false) => ({
      id, isWorker, idleSince: now - age, lastActivityAt: now - age,
    });
    const candidates = [
      at("old", 900_000), at("recent", 600_000), at("new", 5_000),
      at("worker", 350_000, true), at("active-recently", 15_000, true),
    ];
    expect(selectPressureEvictionCandidates(candidates, "high", now, policy).map(c => c.id))
      .toEqual(["worker", "old"]);
    expect(selectPressureEvictionCandidates(candidates, "critical", now, policy).map(c => c.id))
      .toEqual(["worker", "old", "recent"]);
  });

  it("resolves defaults and disables monitoring cleanly when configured with false", () => {
    expect(resolveMemoryPressureConfig(false)).toBeNull();
    const defaults = resolveMemoryPressureConfig();
    expect(defaults).toMatchObject({
      checkIntervalMs: AGY_MEMORY_CHECK_INTERVAL_MS,
      recheckIntervalMs: AGY_MEMORY_RECHECK_INTERVAL_MS,
      evictCooldownMs: AGY_MEMORY_EVICT_COOLDOWN_MS,
      sampleTtlMs: AGY_MEMORY_SAMPLE_TTL_MS,
      highMinIdleMs: AGY_MEMORY_HIGH_MIN_IDLE_MS,
      criticalMinIdleMs: AGY_MEMORY_CRITICAL_MIN_IDLE_MS,
      highMaxEvictPerSweep: AGY_MEMORY_HIGH_MAX_EVICT,
      criticalMaxEvictPerSweep: AGY_MEMORY_CRITICAL_MAX_EVICT,
    });
    const clamped = resolveMemoryPressureConfig({ highMinIdleMs: 10_000, criticalMinIdleMs: 45_000 });
    expect(clamped?.criticalMinIdleMs).toBe(10_000);
  });
});
