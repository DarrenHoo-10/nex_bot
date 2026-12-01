// NexAgent sessions follow this computer's system proxy by default (setting "网络": 跟随系统代理 / 不干预).
// Only a proxy on this machine is adopted; a remote proxy stays an explicit choice in the executor's environment.
// The system bypass list becomes NO_PROXY, always with loopback, so local model gateways stay direct.
import { defaultRunner, type CommandRunner } from "./liveness.ts";

export interface SystemProxy {
  http?: string;
  https?: string;
  bypass: string[];
}

const LOCAL_PROXY_RE = /^(?:https?:\/\/)?(127\.0\.0\.1|localhost|\[::1\]):(\d{1,5})\/?$/i;
const LOOPBACK = ["localhost", "127.0.0.1", "::1"];
const PROXY_KEYS = ["http_proxy", "https_proxy", "all_proxy"];
const WINDOWS_QUERY = "$s=Get-ItemProperty -LiteralPath 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings' -ErrorAction SilentlyContinue; "
  + "if ($s.ProxyEnable -eq 1) { [Console]::Write([string]$s.ProxyServer + \"`n\" + [string]$s.ProxyOverride) }";

function localProxy(raw: string | undefined): string | undefined {
  const match = LOCAL_PROXY_RE.exec(raw?.trim() ?? "");
  if (!match) return undefined;
  const port = Number(match[2]);
  return port >= 1 && port <= 65535 ? `http://${match[1]}:${port}` : undefined;
}

/** True when the environment already names a proxy; that explicit choice wins over the system setting. */
export function hasExplicitProxy(env: NodeJS.ProcessEnv): boolean {
  return Object.entries(env).some(([key, value]) => PROXY_KEYS.includes(key.toLowerCase()) && Boolean(value?.trim()));
}

/** One bypass entry in NO_PROXY form, or null when NO_PROXY cannot express it ("*douyin*", "172.2*", "<local>"). */
export function bypassEntry(entry: string): string | null {
  const value = entry.trim().toLowerCase();
  if (!value || value === "<local>") return null;
  const ip = /^(\d{1,3})((?:\.\d{1,3}){0,3})((?:\.\*)*)$/.exec(value);
  if (ip) {
    const fixed = [ip[1], ...ip[2].split(".").filter(Boolean)];
    if (fixed.some((part) => Number(part) > 255)) return null;
    if (fixed.length === 4) return fixed.join(".");
    if (!ip[3]) return null;
    return [...fixed, ...Array(4 - fixed.length).fill("0")].join(".") + "/" + fixed.length * 8;
  }
  const cidr = /^(\d{1,3})\.(\d{1,3})\/(\d{1,2})$/.exec(value);
  if (cidr) return `${cidr[1]}.${cidr[2]}.0.0/${cidr[3]}`;
  const domain = value.replace(/^\*\.?/, "");
  return /^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)*$/.test(domain) ? domain : null;
}

/** Parses the WinINet values: "host:port" or "http=…;https=…" plus the semicolon-separated ProxyOverride list. */
export function parseWindowsProxy(server: string, override = ""): SystemProxy | null {
  const entries = server.trim().split(";").map((entry) => entry.trim()).filter(Boolean);
  if (!entries.length) return null;
  const common = entries.length === 1 && !entries[0].includes("=") ? entries[0] : undefined;
  const forProtocol = (protocol: string) => entries.find((entry) => entry.toLowerCase().startsWith(protocol + "="))?.split("=", 2)[1] ?? common;
  const http = localProxy(forProtocol("http"));
  const https = localProxy(forProtocol("https"));
  if (!http && !https) return null;
  return { ...(http ? { http } : {}), ...(https ? { https } : {}), bypass: override.split(";") };
}

/** Parses `scutil --proxy` output (macOS). */
export function parseMacProxy(output: string): SystemProxy | null {
  const value = (key: string) => new RegExp(`^\\s*${key}\\s*:\\s*(\\S+)\\s*$`, "m").exec(output)?.[1];
  const pick = (prefix: "HTTP" | "HTTPS") => value(`${prefix}Enable`) === "1" ? localProxy(`${value(`${prefix}Proxy`)}:${value(`${prefix}Port`)}`) : undefined;
  const http = pick("HTTP");
  const https = pick("HTTPS");
  if (!http && !https) return null;
  const list = /ExceptionsList\s*:\s*<array>\s*\{([\s\S]*?)\}/.exec(output)?.[1] ?? "";
  const bypass = [...list.matchAll(/^\s*\d+\s*:\s*(\S+)\s*$/gm)].map((match) => match[1]);
  return { ...(http ? { http } : {}), ...(https ? { https } : {}), bypass };
}

/** The variables a launched CLI receives, in both spellings (curl and Go read lower case, Node tools upper case). */
export function proxyEnvironment(proxy: SystemProxy): Record<string, string> {
  const http = proxy.http ?? proxy.https!;
  const https = proxy.https ?? proxy.http!;
  const noProxy = [...new Set([...LOOPBACK, ...proxy.bypass.map(bypassEntry).filter((entry): entry is string => entry !== null)])].join(",");
  return { HTTP_PROXY: http, http_proxy: http, HTTPS_PROXY: https, https_proxy: https, NO_PROXY: noProxy, no_proxy: noProxy };
}

/** Reads the system proxy now (it can change between launches). Empty when it is off, remote, unreadable, or when
 * the executor's own environment already names a proxy. */
export async function systemProxyEnvironment(
  platform: NodeJS.Platform, env: NodeJS.ProcessEnv, run: CommandRunner = defaultRunner,
): Promise<Record<string, string>> {
  if (hasExplicitProxy(env)) return {};
  let proxy: SystemProxy | null = null;
  if (platform === "win32") {
    const result = await run("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", WINDOWS_QUERY], { env, timeoutMs: 1500 });
    if (result.code !== 0) return {};
    const [server = "", override = ""] = result.stdout.split(/\r?\n/);
    proxy = parseWindowsProxy(server, override);
  } else if (platform === "darwin") {
    const result = await run("scutil", ["--proxy"], { env, timeoutMs: 1500 });
    if (result.code !== 0) return {};
    proxy = parseMacProxy(result.stdout);
  }
  return proxy ? proxyEnvironment(proxy) : {};
}

/** Claude Code applies `~/.claude/settings.json` "env" over its process environment (for example `NO_PROXY=*`), so
 * the same variables are also handed to it as command-line settings, which take precedence over user settings. */
export function claudeNetworkSettings(proxyEnv: Record<string, string>): string | null {
  return Object.keys(proxyEnv).length ? JSON.stringify({ env: proxyEnv }) : null;
}
