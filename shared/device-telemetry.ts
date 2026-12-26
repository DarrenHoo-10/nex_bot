export type ManagedDevicePlatform = "linux" | "windows" | "macos" | "mobile" | "web" | "unknown";

export type NexBotInstallKind =
  | "windows-client"
  | "mac-app"
  | "linux-node"
  | "core-host"
  | "unknown";

export type DeviceNexBotUpgradePhase =
  | "idle"
  | "checking"
  | "downloading"
  | "installing"
  | "restarting"
  | "succeeded"
  | "failed";

export interface DeviceNexBotUpgradeState {
  phase: DeviceNexBotUpgradePhase;
  /** Only a Windows GUI that found the single default-profile migration case can offer this. */
  canRepairDefaultProfile?: boolean;
  requestId?: string;
  targetVersion?: string;
  previousVersion?: string;
  progress?: number;
  startedAt?: number;
  updatedAt?: number;
  error?: string;
  output?: string;
}

export interface DeviceNexBotReportedInfo {
  version?: string;
  installKind?: NexBotInstallKind;
  updatePlatform?: string;
  canRemoteUpgrade?: boolean;
  cannotUpgradeReason?: string;
  serviceUnit?: string;
  serviceScope?: "system" | "user" | "none";
  runtimeMode?: "daemon" | "service" | "app" | "core";
  guiAttached?: boolean;
}

export interface DeviceNexBotInfo extends DeviceNexBotReportedInfo {
  latestVersion?: string;
  updateAvailable?: boolean;
  releaseNotes?: string;
  publishedAt?: string;
  upgrade?: DeviceNexBotUpgradeState;
}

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
  nexbot?: DeviceNexBotInfo;
  wakeable?: boolean;
  wakeState?: "idle" | "waking" | "failed";
  wakeError?: string;
  externalBotId?: string;
  externalBotPlatform?: string;
  externalBotName?: string;
}

const NEXBOT_INSTALL_KINDS = new Set<NexBotInstallKind>([
  "windows-client",
  "mac-app",
  "linux-node",
  "core-host",
  "unknown",
]);
const NEXBOT_UPGRADE_PHASES = new Set<DeviceNexBotUpgradePhase>([
  "idle",
  "checking",
  "downloading",
  "installing",
  "restarting",
  "succeeded",
  "failed",
]);
const NEXBOT_UPDATE_PLATFORMS = new Set(["windows", "mac", "linux-x64", "linux-arm64"]);
const NEXBOT_SERVICE_SCOPES = new Set(["system", "user", "none"]);
const NEXBOT_RUNTIME_MODES = new Set(["daemon", "service", "app", "core"]);

const finite = (value: unknown): number | undefined =>
  typeof value === "number" && Number.isFinite(value) ? value : undefined;

const clamp = (value: number, min: number, max: number) => Math.min(max, Math.max(min, value));

const cleanShortText = (value: unknown, maxLen: number): string | undefined => {
  if (typeof value !== "string") return undefined;
  const trimmed = value.replace(/[\r\n\t\p{Cc}]/gu, " ").trim();
  return trimmed ? trimmed.slice(0, maxLen) : undefined;
};

export function parseDeviceNexBotReportedInfo(raw: unknown): DeviceNexBotReportedInfo | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const input = raw as Record<string, unknown>;
  const version = cleanShortText(input.version, 40);
  const installKind = typeof input.installKind === "string" && NEXBOT_INSTALL_KINDS.has(input.installKind as NexBotInstallKind)
    ? (input.installKind as NexBotInstallKind)
    : undefined;
  const updatePlatform = typeof input.updatePlatform === "string" && NEXBOT_UPDATE_PLATFORMS.has(input.updatePlatform)
    ? input.updatePlatform
    : undefined;
  const canRemoteUpgrade = typeof input.canRemoteUpgrade === "boolean" ? input.canRemoteUpgrade : undefined;
  const cannotUpgradeReason = cleanShortText(input.cannotUpgradeReason, 160);
  const serviceUnit = typeof input.serviceUnit === "string" && /^[A-Za-z0-9@._-]{1,120}$/.test(input.serviceUnit.trim())
    ? input.serviceUnit.trim()
    : undefined;
  const serviceScope = typeof input.serviceScope === "string" && NEXBOT_SERVICE_SCOPES.has(input.serviceScope)
    ? (input.serviceScope as "system" | "user" | "none")
    : undefined;
  const runtimeMode = typeof input.runtimeMode === "string" && NEXBOT_RUNTIME_MODES.has(input.runtimeMode)
    ? (input.runtimeMode as "daemon" | "service" | "app" | "core")
    : undefined;
  const guiAttached = typeof input.guiAttached === "boolean" ? input.guiAttached : undefined;

  if (
    version === undefined &&
    installKind === undefined &&
    updatePlatform === undefined &&
    canRemoteUpgrade === undefined &&
    serviceUnit === undefined &&
    serviceScope === undefined &&
    runtimeMode === undefined &&
    guiAttached === undefined
  ) {
    return null;
  }

  return {
    ...(version !== undefined ? { version } : {}),
    ...(installKind !== undefined ? { installKind } : {}),
    ...(updatePlatform !== undefined ? { updatePlatform } : {}),
    ...(canRemoteUpgrade !== undefined ? { canRemoteUpgrade } : {}),
    ...(cannotUpgradeReason !== undefined ? { cannotUpgradeReason } : {}),
    ...(serviceUnit !== undefined ? { serviceUnit } : {}),
    ...(serviceScope !== undefined ? { serviceScope } : {}),
    ...(runtimeMode !== undefined ? { runtimeMode } : {}),
    ...(guiAttached !== undefined ? { guiAttached } : {}),
  };
}

export function parseDeviceNexBotUpgradeStatus(raw: unknown, fallbackNow = Date.now()): DeviceNexBotUpgradeState | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const input = raw as Record<string, unknown>;
  if (typeof input.phase !== "string" || !NEXBOT_UPGRADE_PHASES.has(input.phase as DeviceNexBotUpgradePhase)) {
    return null;
  }
  const requestId = cleanShortText(input.requestId, 100);
  const targetVersion = cleanShortText(input.targetVersion, 40);
  const previousVersion = cleanShortText(input.previousVersion, 40);
  const rawProgress = finite(input.progress);
  const progress = rawProgress !== undefined ? Math.round(clamp(rawProgress, 0, 1) * 1000) / 1000 : undefined;
  const startedAt = finite(input.startedAt);
  const updatedAt = finite(input.updatedAt) ?? fallbackNow;
  const error = cleanShortText(input.error, 512);
  const output = typeof input.output === "string" && input.output.trim()
    ? input.output.slice(-8192)
    : undefined;

  return {
    phase: input.phase as DeviceNexBotUpgradePhase,
    ...(input.phase === "failed" && error === "registry_missing_on_used_install"
      && input.canRepairDefaultProfile === true && requestId && targetVersion ? { canRepairDefaultProfile: true } : {}),
    ...(requestId ? { requestId } : {}),
    ...(targetVersion ? { targetVersion } : {}),
    ...(previousVersion ? { previousVersion } : {}),
    ...(progress !== undefined ? { progress } : {}),
    ...(startedAt !== undefined ? { startedAt: Math.max(0, Math.round(startedAt)) } : {}),
    updatedAt: Math.max(0, Math.round(updatedAt)),
    ...(error ? { error } : {}),
    ...(output ? { output } : {}),
  };
}

export function isNexBotUpgradeActive(phase: DeviceNexBotUpgradePhase | undefined): boolean {
  return phase === "checking" || phase === "downloading" || phase === "installing" || phase === "restarting";
}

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
