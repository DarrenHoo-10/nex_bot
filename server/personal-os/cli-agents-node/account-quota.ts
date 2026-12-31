// Lightweight per-account weekly quota probe for Codex, Claude Code, and Antigravity CLI.
// Returns compact CliAccountWeeklyWindow[] matching StatsDashboard's weekly (7d / 10080m) semantics.
// Failures resolve to undefined so callers keep any previously cached snapshot.
import { lstat, readFile } from "node:fs/promises";
import path from "node:path";
import type { CliAccountWeeklyWindow } from "../../../shared/cli-agents.ts";
import { killCliTree, spawnCli } from "../../procs.ts";
import type { CliAccountManager, ResolvedAccount } from "./accounts.ts";
import { AGY_USAGE_TIMEOUT_MS, probeAgyUsage, readAgyTokenFile, remainingTimeoutMs, type AgyVerifiedDirIdentity } from "./agy-profile.ts";
import { systemProxyEnvironment } from "./system-proxy.ts";

const PROBE_TIMEOUT_MS = 12_000;

function toEpochMs(raw: unknown): number | undefined {
  if (typeof raw === "number" && Number.isFinite(raw) && raw > 0) {
    return raw > 1e12 ? Math.round(raw) : Math.round(raw * 1000);
  }
  if (typeof raw === "string" && raw.trim()) {
    const parsed = Date.parse(raw);
    if (Number.isFinite(parsed) && parsed > 0) return parsed;
  }
  return undefined;
}

function isWeeklyWindow(label: unknown, minutes: unknown): boolean {
  const s = typeof label === "string" ? label.toLowerCase() : "";
  if (s === "weekly" || s === "7d" || s.includes("week") || s.includes("7_day") || s.includes("7day")) return true;
  return typeof minutes === "number" && Math.abs(minutes - 10_080) <= 120;
}

function clampPercent(raw: unknown): number | null {
  if (typeof raw !== "number" || !Number.isFinite(raw)) return null;
  return Math.max(0, Math.min(100, Math.round(raw * 100) / 100));
}

export function createAccountQuotaProbe(
  accounts: CliAccountManager,
  baseEnv?: NodeJS.ProcessEnv,
  systemProxy?: (platform: NodeJS.Platform, env: NodeJS.ProcessEnv) => Promise<Record<string, string>>,
) {
  return async (
    resolved: ResolvedAccount,
    executable: string | null,
    deadlineAt?: number,
  ): Promise<CliAccountWeeklyWindow[] | undefined> => {
    const ctx = accounts.probeContext();
    const effectiveEnv = baseEnv ?? ctx.env;
    const effectiveProxy = systemProxy ?? ctx.systemProxy;
    const engine = resolved.row.engine;
    if (engine === "codex") return probeCodexWeekly(executable, accounts.buildIsolatedEnv(resolved, effectiveEnv), deadlineAt);
    if (engine === "claude") return probeClaudeWeekly(resolved.effectiveDir, deadlineAt);
    if (engine === "agy") return probeAgyWeekly(accounts, executable, resolved, effectiveEnv, ctx.platform, effectiveProxy, deadlineAt);
    return undefined;
  };
}

async function probeCodexWeekly(
  executable: string | null,
  env: NodeJS.ProcessEnv,
  deadlineAt?: number,
): Promise<CliAccountWeeklyWindow[] | undefined> {
  if (!executable) return undefined;
  const timeout = remainingTimeoutMs(deadlineAt, PROBE_TIMEOUT_MS);
  if (timeout === null) return undefined;
  const child = spawnCli(executable, ["app-server"], { env, stdio: ["pipe", "pipe", "pipe"] });
  let buf = "";
  const now = Date.now();
  return new Promise<CliAccountWeeklyWindow[] | undefined>((resolve) => {
    let done = false;
    const finish = (value: CliAccountWeeklyWindow[] | undefined) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      void killCliTree(child, 1000).catch(() => {});
      resolve(value);
    };
    const timer = setTimeout(() => finish(undefined), timeout);
    timer.unref?.();
    const send = (payload: Record<string, unknown>) => {
      if (!child.stdin.destroyed) child.stdin.write(`${JSON.stringify(payload)}\n`);
    };
    const handle = (line: string) => {
      if (!line.trim()) return;
      let msg: Record<string, unknown>;
      try { msg = JSON.parse(line) as Record<string, unknown>; } catch { return; }
      if (msg.id === 1) {
        if (msg.error || msg.result === undefined) { finish(undefined); return; }
        send({ jsonrpc: "2.0", method: "initialized" });
        send({ jsonrpc: "2.0", id: 2, method: "account/rateLimits/read", params: {} });
        return;
      }
      if (msg.id === 2) {
        if (msg.error) { finish(undefined); return; }
        const res = msg.result as Record<string, unknown> | undefined;
        const limits = (res?.rateLimits ?? res) as Record<string, unknown> | undefined;
        const out: CliAccountWeeklyWindow[] = [];
        const secondary = limits?.secondary as Record<string, unknown> | undefined;
        const primary = limits?.primary as Record<string, unknown> | undefined;
        const candidate = secondary && isWeeklyWindow(secondary.label, secondary.windowDurationMins)
          ? secondary
          : primary && isWeeklyWindow(primary.label, primary.windowDurationMins)
            ? primary
            : undefined;
        if (candidate) {
          const used = clampPercent(candidate.usedPercent ?? candidate.used_percent);
          if (used !== null) {
            out.push({ usedPercent: used, resetsAt: toEpochMs(candidate.resetsAt ?? candidate.resets_at), observedAt: now });
          }
        }
        finish(out);
      }
    };
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk: string) => {
      buf += chunk;
      let idx: number;
      while ((idx = buf.indexOf("\n")) >= 0) {
        handle(buf.slice(0, idx));
        buf = buf.slice(idx + 1);
      }
    });
    child.on("error", () => finish(undefined));
    child.on("close", () => finish(undefined));
    send({ jsonrpc: "2.0", id: 1, method: "initialize", params: { clientInfo: { name: "nexbot", version: "1.0.0" }, capabilities: {} } });
  });
}

async function probeClaudeWeekly(
  configDir: string,
  deadlineAt?: number,
): Promise<CliAccountWeeklyWindow[] | undefined> {
  // File-backed OAuth credentials (Linux/Windows). macOS Keychain logins may not have this file.
  let token: string | undefined;
  try {
    const credPath = path.join(configDir, ".credentials.json");
    const st = await lstat(credPath);
    if (st.isSymbolicLink() || !st.isFile()) return undefined;
    const raw = await readFile(credPath, "utf8");
    const parsed = JSON.parse(raw) as { claudeAiOauth?: { accessToken?: string } };
    token = parsed.claudeAiOauth?.accessToken?.trim() || undefined;
  } catch {
    return undefined;
  }
  if (!token) return undefined;
  const timeout = remainingTimeoutMs(deadlineAt, PROBE_TIMEOUT_MS);
  if (timeout === null) return undefined;
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeout);
  timer.unref?.();
  try {
    const response = await fetch("https://api.anthropic.com/api/oauth/usage", {
      headers: {
        Authorization: `Bearer ${token}`,
        "anthropic-beta": "oauth-2025-04-20",
        Accept: "application/json",
      },
      signal: controller.signal,
    });
    if (!response.ok) return undefined;
    const body = (await response.json()) as Record<string, { utilization?: number; resets_at?: string } | undefined>;
    const weekly = body.seven_day ?? body.seven_day_sonnet ?? body.weekly;
    const used = weekly ? clampPercent(weekly.utilization) : null;
    if (used === null) return [];
    return [{ usedPercent: used, resetsAt: toEpochMs(weekly?.resets_at), observedAt: Date.now() }];
  } catch {
    return undefined;
  } finally {
    clearTimeout(timer);
  }
}

async function probeAgyWeekly(
  accounts: CliAccountManager,
  executable: string | null,
  resolved: ResolvedAccount,
  baseEnv: NodeJS.ProcessEnv,
  platform: NodeJS.Platform,
  systemProxy?: (platform: NodeJS.Platform, env: NodeJS.ProcessEnv) => Promise<Record<string, string>>,
  deadlineAt?: number,
): Promise<CliAccountWeeklyWindow[] | undefined> {
  // Account-pool rows have no pool-side quota API; never display the host personal account's quota.
  if (resolved.row.pool) return undefined;
  if (!executable) return undefined;
  if (remainingTimeoutMs(deadlineAt, AGY_USAGE_TIMEOUT_MS) === null) return undefined;
  const verifyDir = resolved.row.builtIn ? undefined : () => accounts.verifyAccountDirIdentity(resolved);
  let targetDir = resolved.effectiveDir;
  let initialIdentity: AgyVerifiedDirIdentity | undefined;
  if (verifyDir) {
    try {
      const verified = await verifyDir();
      initialIdentity = verified;
      targetDir = verified.effectiveReal;
    } catch {
      return undefined;
    }
    if (!(await readAgyTokenFile(targetDir, baseEnv, platform))) {
      return undefined;
    }
  }
  if (remainingTimeoutMs(deadlineAt, AGY_USAGE_TIMEOUT_MS) === null) return undefined;
  const proxyEnv = await (systemProxy ?? systemProxyEnvironment)(platform, baseEnv).catch(() => ({}));
  if (remainingTimeoutMs(deadlineAt, AGY_USAGE_TIMEOUT_MS) === null) return undefined;
  const res = await probeAgyUsage({
    executable,
    appDataDir: resolved.effectiveDir,
    builtIn: resolved.row.builtIn,
    baseEnv,
    platform,
    proxyEnv,
    verifyDir,
    ...(initialIdentity ? { initialIdentity } : {}),
    deadlineAt,
  }).catch(() => ({ kind: "failed" as const }));
  return res.kind === "ok" ? res.weekly : undefined;
}
