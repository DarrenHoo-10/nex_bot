import path from "node:path";
import { getEnvVar } from "./account-env.ts";

export type AgyRotateMode = "off" | "endpoint" | "shim";

export interface AgyRotateConfig {
  readonly mode: AgyRotateMode;
  /** Loopback HTTP endpoint exposed by an agy-rotate local agent. */
  readonly endpoint?: string;
  /** Optional absolute path to the agy-rotate shim. This avoids PATH ambiguity in desktop apps. */
  readonly shimPath?: string;
  /** Configuration is reported to AGY sessions and does not break other engines. */
  readonly error?: string;
}
export const AGY_ROTATE_MODE_ENV = "NEXBOT_AGY_ROTATE_MODE";
export const AGY_ROTATE_ENDPOINT_ENV = "NEXBOT_AGY_ROTATE_ENDPOINT";
export const AGY_ROTATE_SHIM_ENV = "NEXBOT_AGY_ROTATE_SHIM";

function loopbackHost(hostname: string): boolean {
  const host = hostname.toLowerCase().replace(/^\[|\]$/g, "");
  return host === "localhost" || host === "127.0.0.1" || host === "::1";
}

/**
 * Reads the device-local agy-rotate setting. Only the local agent endpoint is
 * accepted here. The public gateway URL and machine token belong to the
 * agy-rotate client installation and must never be passed to AGY or stored in
 * ordinary NexBot settings.
 */
export function agyRotateConfigFromEnv(
  env: NodeJS.ProcessEnv = process.env,
  platform: NodeJS.Platform = process.platform,
): AgyRotateConfig {
  const rawMode = getEnvVar(env, AGY_ROTATE_MODE_ENV, platform)?.trim().toLowerCase() ?? "";
  const rawEndpoint = getEnvVar(env, AGY_ROTATE_ENDPOINT_ENV, platform)?.trim() ?? "";
  const rawShimPath = getEnvVar(env, AGY_ROTATE_SHIM_ENV, platform)?.trim() ?? "";
  const mode = rawMode || (rawEndpoint ? "endpoint" : "off");
  // `off` is an explicit kill switch. Ignore stale endpoint/shim values so a
  // user can disable rotation without taking down the whole device bridge.
  if (mode === "off") return { mode };
  if (mode !== "endpoint" && mode !== "shim") {
    return { mode: "off", error: `${AGY_ROTATE_MODE_ENV} 必须是 off、endpoint 或 shim` };
  }
  if (mode === "shim") {
    if (rawEndpoint) return { mode, error: `${AGY_ROTATE_ENDPOINT_ENV} 不能和 shim 模式一起使用` };
    if (!rawShimPath) return { mode, error: `${AGY_ROTATE_SHIM_ENV} 在 shim 模式下不能为空` };
    const api = platform === "win32" ? path.win32 : path.posix;
    if (!api.isAbsolute(rawShimPath)) return { mode, error: `${AGY_ROTATE_SHIM_ENV} 必须是绝对路径` };
    return { mode, shimPath: api.normalize(rawShimPath) };
  }
  if (rawShimPath) return { mode, error: `${AGY_ROTATE_SHIM_ENV} 只能和 shim 模式一起使用` };
  if (!rawEndpoint) return { mode, error: `${AGY_ROTATE_ENDPOINT_ENV} 在 endpoint 模式下不能为空` };
  let parsed: URL;
  try {
    parsed = new URL(rawEndpoint);
  } catch {
    return { mode, error: `${AGY_ROTATE_ENDPOINT_ENV} 必须是有效的本机 URL` };
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return { mode, error: `${AGY_ROTATE_ENDPOINT_ENV} 只支持 http 或 https` };
  }
  if (!loopbackHost(parsed.hostname) || parsed.username || parsed.password || parsed.search || parsed.hash || (parsed.pathname !== "/" && parsed.pathname !== "")) {
    return { mode, error: `${AGY_ROTATE_ENDPOINT_ENV} 必须指向不带凭据和路径的本机 endpoint` };
  }
  return { mode, endpoint: parsed.origin };
}
