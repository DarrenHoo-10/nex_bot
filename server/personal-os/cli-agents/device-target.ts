import path from "node:path";
import { SUPPORTED_TEAM_ENGINES } from "../../../shared/cli-dispatch.ts";
import {
  CLI_ERROR_TEXT, CLI_LIMITS, CLI_OUTDATED_TEXT, cliPermissionModes, isAbsoluteCwd,
  type CliAgentsCapability, type CliDirListing, type CliEngine,
} from "../../../shared/cli-agents.ts";
import { hasDotSegment } from "./bot-links.ts";
import { CliOpError, DISPATCH_PERMISSIONS, type CliAgentHub } from "./hub.ts";

export { SUPPORTED_TEAM_ENGINES };

export type DeviceTargetStatus = "online" | "sleeping" | "offline";

export interface DeviceTarget {
  id: string;
  name: string;
  platform: string;
  current: boolean;
  online: boolean;
  status: DeviceTargetStatus;
  wakeable: boolean;
  wakeState?: "idle" | "waking" | "failed";
  wakeError?: string;
  needsUpgrade: boolean;
  engines: CliEngine[];
}

export interface AccountDeviceRow {
  id: string;
  name: string;
  platform: string;
  capability?: CliAgentsCapability;
  wakeable?: boolean;
  wakeState?: "idle" | "waking" | "failed";
  wakeError?: string;
  cachedCapability?: CliAgentsCapability;
}

function supportedEnginesFromCap(capability: CliAgentsCapability | undefined, enabled: readonly CliEngine[]): { supported: boolean; engines: CliEngine[] } {
  if (!capability) return { supported: false, engines: [] };
  const features = capability.features ?? [];
  const supported = features.includes("team") && features.includes("permissions");
  if (!supported) return { supported: false, engines: [] };
  const engines = capability.engines.filter((engine) => {
    if (!(SUPPORTED_TEAM_ENGINES as readonly string[]).includes(engine)) return false;
    if ((engine === "claude" || engine === "codex") && !capability.terminal.ready) return false;
    if (!enabled.includes(engine)) return false;
    return cliPermissionModes(engine, features).includes(DISPATCH_PERMISSIONS);
  });
  return { supported: true, engines };
}

export function mapDeviceTarget(
  { id, name, platform, capability, wakeable: rawWakeable, wakeState, wakeError, cachedCapability }: AccountDeviceRow,
  sourceId: string,
  enabled: readonly CliEngine[],
): DeviceTarget {
  const online = !!capability;
  const wakeable = Boolean(rawWakeable);
  const status: DeviceTargetStatus = online ? "online" : wakeable ? "sleeping" : "offline";
  const live = supportedEnginesFromCap(capability, enabled);
  const needsUpgrade = online && !live.supported;
  // Sleeping devices may report last known engines for discovery display; launches always wake and revalidate live capability.
  const engines = online
    ? live.engines
    : status === "sleeping"
      ? supportedEnginesFromCap(cachedCapability, enabled).engines
      : [];
  return {
    id,
    name,
    platform,
    current: id === sourceId,
    online,
    status,
    wakeable,
    ...(wakeState ? { wakeState } : {}),
    ...(wakeError ? { wakeError } : {}),
    needsUpgrade,
    engines,
  };
}

export function deviceTargets(hub: CliAgentHub, sourceId: string, enabled: readonly CliEngine[]): DeviceTarget[] {
  const devices = hub.sessionOpenDevices(sourceId);
  if (!devices.some((d) => d.id === sourceId && d.capability)) throw new CliOpError("device_offline");
  return devices.map((row) => mapDeviceTarget(row, sourceId, enabled));
}

/** Bound desktop devices for the workspace owner without requiring `currentDeviceId` to be online/synced
 * (used for owner-initiated retries and deferred ready-task launches on reconnect). */
export function accountDeviceTargets(hub: CliAgentHub, currentDeviceId: string, enabled: readonly CliEngine[]): DeviceTarget[] {
  return hub.accountDesktopDevices().map((row) => mapDeviceTarget(row, currentDeviceId, enabled));
}

export interface SelectDeviceOptions {
  /** Allow selecting a sleeping (wakeable) cloud computer without throwing `device_offline`. */
  allowSleeping?: boolean;
}

function offlineReasonFor(device: DeviceTarget, selectorHint?: string): string {
  if (device.status === "sleeping") {
    const arg = selectorHint ? JSON.stringify(selectorHint) : JSON.stringify(device.name);
    return `目标电脑 ${JSON.stringify(device.name)} 正在休眠，只读查询不自动唤醒以免消耗额度；可先运行 \`nex wake ${arg}\` 唤醒，或直接用 \`nex start ... --device ${arg}\` 按需唤醒并派发`;
  }
  if (device.wakeState === "failed") {
    return `目标电脑 ${JSON.stringify(device.name)} 唤醒已失效，请重新绑定`;
  }
  return "目标电脑离线或未开启 NexAgent";
}

export function selectDevice(devices: readonly DeviceTarget[], selector: unknown, options: SelectDeviceOptions = {}): DeviceTarget {
  if (selector === undefined) {
    const current = devices.find((d) => d.current);
    if (!current || !current.online) throw new CliOpError("device_offline");
    return current;
  }
  if (typeof selector !== "string" || !selector.trim() || selector.length > CLI_LIMITS.deviceName || /\p{Cc}/u.test(selector)) {
    throw new CliOpError("invalid", "请用 nex devices 查看设备名称或 ID");
  }
  const value = selector.trim();
  const byId = devices.find((d) => d.id === value);
  const matches = byId ? [byId] : devices.filter((d) => d.name.trim().toLowerCase() === value.toLowerCase());
  if (!matches.length) throw new CliOpError("not_found", "找不到目标设备，请用 nex devices 查看本账号的电脑");
  if (matches.length !== 1) throw new CliOpError("conflict", "存在同名设备，请用 nex devices 查看并指定设备 ID");
  const chosen = matches[0];
  if (!chosen.online && !(options.allowSleeping && chosen.status === "sleeping")) {
    throw new CliOpError("device_offline", offlineReasonFor(chosen, value));
  }
  return chosen;
}

/** Strict ID-only lookup for internal persisted `device_id` references (e.g. `--in <worker>`, user retry).
 * Never falls back to name matching or to the local device. */
export function selectDeviceById(devices: readonly DeviceTarget[], deviceId: string, options: SelectDeviceOptions = {}): DeviceTarget {
  if (typeof deviceId !== "string" || !deviceId.trim() || deviceId.length > 128 || /\p{Cc}/u.test(deviceId)) {
    throw new CliOpError("invalid", "无效的目标设备 ID");
  }
  const match = devices.find((d) => d.id === deviceId.trim());
  if (!match) throw new CliOpError("not_found", "找不到目标设备，请用 nex devices 查看本账号的电脑");
  if (!match.online && !(options.allowSleeping && match.status === "sleeping")) {
    throw new CliOpError("device_offline", offlineReasonFor(match, match.id));
  }
  return match;
}

/** Validates that `engine` is installed, enabled, terminal-ready, and supports full dispatch permissions on `target`. */
export function validateTargetEngine(
  target: DeviceTarget,
  capability: CliAgentsCapability | undefined,
  engine: CliEngine,
  enabled: readonly CliEngine[],
  displayName: string,
): { ok: true } | { ok: false; error: string } {
  if (!target.online || !capability) {
    return { ok: false, error: target.current ? CLI_ERROR_TEXT.device_offline : "目标电脑离线或未开启 NexAgent" };
  }
  const features = capability.features ?? [];
  if (target.needsUpgrade || !features.includes("team") || !features.includes("permissions")) {
    return { ok: false, error: CLI_OUTDATED_TEXT };
  }
  if (!(SUPPORTED_TEAM_ENGINES as readonly string[]).includes(engine)) {
    return { ok: false, error: `不支持的 Agent：${engine}。可用：${SUPPORTED_TEAM_ENGINES.join(", ")}` };
  }
  if (!enabled.includes(engine)) {
    return { ok: false, error: `${displayName} 已在协作设置中停用` };
  }
  if (!capability.engines.includes(engine)) {
    return {
      ok: false,
      error: target.current
        ? `${displayName} 未在这台电脑上安装`
        : `${displayName} 未在目标电脑 ${JSON.stringify(target.name)} 上安装`,
    };
  }
  if ((engine === "claude" || engine === "codex") && !capability.terminal.ready) {
    return {
      ok: false,
      error: target.current ? CLI_ERROR_TEXT.hc_unavailable : `目标电脑 ${JSON.stringify(target.name)} 终端未就绪`,
    };
  }
  if (!cliPermissionModes(engine, features).includes(DISPATCH_PERMISSIONS) || !target.engines.includes(engine)) {
    return { ok: false, error: CLI_OUTDATED_TEXT };
  }
  return { ok: true };
}

/** A null result requests the target's roots. Never expand ~ on Core or the calling machine. */
export function remoteCwd(platform: string, raw: unknown, roots?: CliDirListing): string | null {
  if (typeof raw !== "string" || !raw.trim()) throw new CliOpError("invalid", "跨设备派发工人时，请用 --cwd 指定目标电脑上的项目目录");
  const windows = platform === "windows";
  const api = windows ? path.win32 : path.posix;
  const localAbsolute = (value: string) => isAbsoluteCwd(value) && (windows ? /^[A-Za-z]:[\\/]/.test(value) : value.startsWith("/") && !value.startsWith("//"));
  const invalid = () => new CliOpError("invalid", "--cwd 须为目标电脑上的本地绝对路径或 ~/ 路径，不能含 . 或 .. 路径段");
  if (raw !== raw.trim() || raw.length > CLI_LIMITS.cwd || /\p{Cc}/u.test(raw) || hasDotSegment(raw.replaceAll("\\", "/"))) throw invalid();
  let cwd = raw;
  if (raw === "~" || raw.startsWith("~/") || (windows && raw.startsWith("~\\"))) {
    const suffix = raw.slice(2);
    if (/^[\\/]|^[A-Za-z]:/.test(suffix)) throw invalid();
    if (!roots) return null;
    // listDirs("") returns only drive roots (or /) and the home directory, in no guaranteed order.
    const homes = roots.entries.filter((entry) => localAbsolute(entry.path) && api.dirname(entry.path) !== entry.path);
    if (roots.path || !roots.exists || homes.length !== 1) throw new CliOpError("invalid", "无法确定目标电脑的主目录，请使用绝对路径");
    cwd = api.join(homes[0].path, suffix);
  }
  if (!localAbsolute(cwd) || hasDotSegment(cwd) || /\p{Cc}/u.test(cwd)) throw invalid();
  return cwd;
}
