export type ManagedDevicePlatform = "linux" | "windows" | "macos" | "mobile" | "web" | "unknown";

export interface DeviceTelemetry {
  sampledAt: number;
  cpuPercent: number;
  cpuHistory?: number[];
  cpuCores: number;
  cpuModel?: string;
  loadAvg?: [number, number, number];
  memUsedBytes: number;
  memTotalBytes: number;
  diskUsedBytes?: number;
  diskTotalBytes?: number;
  diskMount?: string;
  uptimeSec: number;
}

export interface ManagedDeviceView {
  id: string;
  kind: "computer" | "client";
  deviceId?: string;
  sessionId?: string;
  name: string;
  platform: ManagedDevicePlatform;
  osLabel?: string;
  hostname?: string;
  online: boolean;
  isCurrent: boolean;
  isHost?: boolean;
  lastSeenAt?: number;
  activeSessions: number;
  engines: string[];
  telemetry?: DeviceTelemetry;
  wakeable?: boolean;
  wakeState?: "idle" | "waking" | "failed";
  wakeError?: string;
  externalBotId?: string;
  externalBotPlatform?: string;
  externalBotName?: string;
}

const finite = (value: unknown): number | undefined =>
  typeof value === "number" && Number.isFinite(value) ? value : undefined;

const clamp = (value: number, min: number, max: number) => Math.min(max, Math.max(min, value));

export function parseDeviceTelemetry(raw: unknown, fallbackNow = Date.now()): DeviceTelemetry | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const input = raw as Record<string, unknown>;
  const cpuPercent = finite(input.cpuPercent);
  const cpuCores = finite(input.cpuCores);
  const memUsedBytes = finite(input.memUsedBytes);
  const memTotalBytes = finite(input.memTotalBytes);
  const uptimeSec = finite(input.uptimeSec);
  if (
    cpuPercent === undefined ||
    cpuCores === undefined ||
    memUsedBytes === undefined ||
    memTotalBytes === undefined ||
    uptimeSec === undefined ||
    memTotalBytes <= 0 ||
    cpuCores <= 0
  ) {
    return null;
  }

  let loadAvg: [number, number, number] | undefined;
  if (Array.isArray(input.loadAvg) && input.loadAvg.length === 3) {
    const a = finite(input.loadAvg[0]);
    const b = finite(input.loadAvg[1]);
    const c = finite(input.loadAvg[2]);
    if (a !== undefined && b !== undefined && c !== undefined && a >= 0 && b >= 0 && c >= 0) {
      loadAvg = [Math.round(a * 100) / 100, Math.round(b * 100) / 100, Math.round(c * 100) / 100];
    }
  }

  const diskTotal = finite(input.diskTotalBytes);
  const diskUsed = finite(input.diskUsedBytes);
  const hasDisk = diskTotal !== undefined && diskUsed !== undefined && diskTotal > 0 && diskUsed >= 0;
  const cpuModel = typeof input.cpuModel === "string" ? input.cpuModel.trim().slice(0, 80) : "";
  const diskMount = typeof input.diskMount === "string" ? input.diskMount.trim().slice(0, 32) : "";
  const sampledAt = finite(input.sampledAt) ?? fallbackNow;

  let cpuHistory: number[] | undefined;
  if (Array.isArray(input.cpuHistory)) {
    const cleaned = input.cpuHistory
      .map(finite)
      .filter((n): n is number => n !== undefined)
      .slice(-16)
      .map((n) => Math.round(clamp(n, 0, 100)));
    if (cleaned.length > 0) cpuHistory = cleaned;
  }

  return {
    sampledAt: Math.max(0, Math.round(sampledAt)),
    cpuPercent: Math.round(clamp(cpuPercent, 0, 100)),
    ...(cpuHistory ? { cpuHistory } : {}),
    cpuCores: Math.min(1024, Math.max(1, Math.round(cpuCores))),
    ...(cpuModel ? { cpuModel } : {}),
    ...(loadAvg ? { loadAvg } : {}),
    memUsedBytes: Math.round(clamp(memUsedBytes, 0, memTotalBytes)),
    memTotalBytes: Math.round(memTotalBytes),
    ...(hasDisk
      ? {
          diskUsedBytes: Math.round(clamp(diskUsed, 0, diskTotal)),
          diskTotalBytes: Math.round(diskTotal),
          ...(diskMount ? { diskMount } : {}),
        }
      : {}),
    uptimeSec: Math.max(0, Math.round(uptimeSec)),
  };
}

export function inferClientPlatform(name: string): ManagedDevicePlatform {
  const lower = name.toLowerCase();
  if (/\b(android|iphone|ipad|ios|mobile|phone|pixel|huawei|xiaomi|redmi|honor|oppo|vivo|oneplus|samsung)\b|手机/.test(lower)) {
    return "mobile";
  }
  if (/\b(browser|chrome|safari|firefox|edge|web)\b|浏览器/.test(lower)) {
    return "web";
  }
  if (/\b(mac|macos|darwin|macbook|imac)\b/.test(lower)) return "macos";
  // "Win11 Dev", "Windows 11": a version number may follow without a word boundary
  if (/\bwin(?:dows)?(?:\s?\d{1,2})?\b/.test(lower)) return "windows";
  if (/\b(linux|ubuntu|debian|centos|fedora|arch|alpine)\b/.test(lower)) return "linux";
  return "unknown";
}
