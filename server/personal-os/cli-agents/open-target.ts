import path from "node:path";
import {
  CLI_LIMITS, cliPermissionModes, isAbsoluteCwd,
  type CliDirListing, type CliEngine, type CliPermissionMode,
} from "../../../shared/cli-agents.ts";
import { hasDotSegment } from "./bot-links.ts";
import { CliOpError, type CliAgentHub } from "./hub.ts";

export function openTargets(hub: CliAgentHub, sourceId: string, restricted: boolean, enabled: readonly CliEngine[]) {
  const devices = hub.sessionOpenDevices(sourceId);
  if (!devices.some((d) => d.id === sourceId && d.capability)) throw new CliOpError("device_offline");
  return devices.map(({ id, name, platform, capability }) => {
    const modes = new Map<CliEngine, CliPermissionMode>();
    if (capability) {
      for (const engine of capability.engines) {
        if ((engine === "claude" || engine === "codex") && !capability.terminal.ready) continue;
        // ZCode can open standalone sessions but is not in the collaboration worker settings.
        if (engine !== "zcode" && !enabled.includes(engine)) continue;
        const available = cliPermissionModes(engine, capability.features ?? []);
        const mode = available.find((m) => restricted ? m === "readonly" || m === "plan" : m === "ask");
        if (mode) modes.set(engine, mode);
      }
    }
    return { id, name, platform, local: id === sourceId, online: !!capability, engines: [...modes.keys()], modes };
  });
}

export function selectOpenTarget(devices: ReturnType<typeof openTargets>, selector: unknown) {
  if (selector === undefined) return devices.find((d) => d.local)!;
  if (typeof selector !== "string" || !selector.trim() || selector.length > CLI_LIMITS.deviceName || /\p{Cc}/u.test(selector)) {
    throw new CliOpError("invalid", "请用 nex devices 查看设备名称或 ID");
  }
  const value = selector.trim();
  const byId = devices.find((d) => d.id === value);
  const matches = byId ? [byId] : devices.filter((d) => d.name.trim().toLowerCase() === value.toLowerCase());
  if (!matches.length) throw new CliOpError("not_found", "找不到目标设备，请用 nex devices 查看本账号的电脑");
  if (matches.length !== 1) throw new CliOpError("conflict", "存在同名设备，请用 nex devices 查看并指定设备 ID");
  if (!matches[0].online) throw new CliOpError("device_offline", "目标电脑离线或未开启 NexAgent");
  return matches[0];
}

/** A null result requests the target's roots. Never expand ~ on Core or the calling machine. */
export function remoteOpenCwd(platform: string, raw: unknown, roots?: CliDirListing): string | null {
  if (typeof raw !== "string" || !raw.trim()) throw new CliOpError("invalid", "跨设备开启会话时，请用 --cwd 指定目标电脑上的项目目录");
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
