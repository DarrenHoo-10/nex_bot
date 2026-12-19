// Antigravity CLI (`agy` 1.5.16+) credential file discovery, isolated HOME sandbox,
// and `usage --json` probing. Never logs or returns credential contents in errors.
import { createHash } from "node:crypto";
import { constants as fsConstants } from "node:fs";
import { chmod, lstat, mkdir, mkdtemp, open, realpath, rm, stat, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import {
  CLI_ACCOUNT_LIMITS,
  CLI_OP_TIMEOUT_MS,
  type CliAccountWeeklyWindow,
} from "../../../shared/cli-agents.ts";
import { execCli } from "../../procs.ts";
import {
  HOST_AUTH_STRIP_ENV_VARS,
  assignEnvVars,
  getEnvVar,
  mergeProxyEnv,
  stripEnvVars,
} from "./account-env.ts";
import { normalizeFsKey } from "./codex-shadow-home.ts";

export const AGY_LEGACY_TOKEN_FILE = "antigravity-oauth-token";
export const AGY_UNIFIED_TOKEN_FILE = "antigravity-oauth-token-unified";
export const AGY_UNIFIED_MARKER_FILE = "antigravity-oauth-token-unified-session";
export const AGY_CREDENTIAL_FILES = [
  AGY_LEGACY_TOKEN_FILE,
  AGY_UNIFIED_TOKEN_FILE,
  AGY_UNIFIED_MARKER_FILE,
] as const;

/** Strictly below `CLI_OP_TIMEOUT_MS.account_probe` (30_000 ms). */
export const AGY_USAGE_TIMEOUT_MS = 25_000;
/** Bounded to leave 2 s headroom below `CLI_OP_TIMEOUT_MS.models` (16_000 ms -> 14_000 ms). */
export const AGY_MODELS_TIMEOUT_MS = Math.min(15_000, CLI_OP_TIMEOUT_MS.models - 2_000);
export const AGY_MAX_TOKEN_BYTES = 1024 * 1024;

const DEFAULT_SSH_CONNECTION = "127.0.0.1 0 127.0.0.1 0";
const AGY_UNAUTH_RE = /please sign in|not logged in|logged out|no credentials|unauthenticated|unauthorized|login required/i;
const AGY_UNSUPPORTED_RE = /unexpected argument "usage"|unknown command.*usage/i;
const MIN_REMAINING_TIMEOUT_MS = 1_000;
const READ_CHUNK_BYTES = 64 * 1024;

export interface AgyTokenFile {
  readonly fileName: typeof AGY_LEGACY_TOKEN_FILE | typeof AGY_UNIFIED_TOKEN_FILE;
  readonly filePath: string;
  readonly raw: string;
  readonly fingerprint: string;
  readonly unified: boolean;
  readonly mtimeMs: number;
  readonly ino: number;
  readonly size: number;
}

export interface AgyVerifiedDirIdentity {
  readonly geminiReal: string;
  readonly effectiveReal: string;
  readonly geminiFsId?: string;
  readonly effectiveFsId?: string;
}

/** Strict directory identity equality (compares device/inode whenever either side provides it). */
export function sameAgyDirIdentity(
  a: AgyVerifiedDirIdentity | undefined,
  b: AgyVerifiedDirIdentity | undefined,
): boolean {
  if (!a || !b) return false;
  if (a.geminiReal !== b.geminiReal || a.effectiveReal !== b.effectiveReal) return false;
  if ((a.geminiFsId || b.geminiFsId) && a.geminiFsId !== b.geminiFsId) return false;
  if ((a.effectiveFsId || b.effectiveFsId) && a.effectiveFsId !== b.effectiveFsId) return false;
  return true;
}

/** Lightweight parent/child directory identity check against a previously verified
 * `AgyVerifiedDirIdentity` (avoids re-scanning all peers while closing async windows
 * such as `resolveProxyEnv()`). */
export async function reverifyAgyDirIdentity(
  appDataDir: string,
  expected: AgyVerifiedDirIdentity,
  platform: NodeJS.Platform = process.platform,
): Promise<boolean> {
  if (!appDataDir) return false;
  const api = platform === "win32" ? path.win32 : path.posix;
  const parentLiteral = api.dirname(appDataDir);
  if (!parentLiteral || parentLiteral === appDataDir) return false;
  try {
    const [parentLst, appLst] = await Promise.all([lstat(parentLiteral), lstat(appDataDir)]);
    if (parentLst.isSymbolicLink() || !parentLst.isDirectory()) return false;
    if (appLst.isSymbolicLink() || !appLst.isDirectory()) return false;
    const [geminiReal, effectiveReal] = await Promise.all([realpath(parentLiteral), realpath(appDataDir)]);
    const [geminiSt, effectiveSt] = await Promise.all([stat(geminiReal), stat(effectiveReal)]);
    if (!geminiSt.isDirectory() || !effectiveSt.isDirectory()) return false;
    if (
      normalizeFsKey(api.dirname(effectiveReal), platform) !== normalizeFsKey(geminiReal, platform)
      || normalizeFsKey(api.basename(effectiveReal), platform) !== normalizeFsKey(api.basename(appDataDir), platform)
    ) {
      return false;
    }
    const current: AgyVerifiedDirIdentity = {
      geminiReal,
      effectiveReal,
      ...(geminiSt.ino > 0 ? { geminiFsId: `${geminiSt.dev}:${geminiSt.ino}` } : {}),
      ...(effectiveSt.ino > 0 ? { effectiveFsId: `${effectiveSt.dev}:${effectiveSt.ino}` } : {}),
    };
    return sameAgyDirIdentity(current, expected);
  } catch {
    return false;
  }
}

export interface AgyIsolatedHomeOptions {
  readonly appDataDir: string;
  readonly baseEnv: NodeJS.ProcessEnv;
  readonly platform?: NodeJS.Platform;
  readonly proxyEnv?: Record<string, string>;
  readonly verifyDir?: () => Promise<AgyVerifiedDirIdentity | void>;
  /** Already-verified directory identity for the same phase (skips only the pre-`fn` `verifyDir` call; post-`fn` re-verification still runs). */
  readonly initialIdentity?: AgyVerifiedDirIdentity;
}

export interface AgyIsolatedHomeContext {
  readonly home: string;
  readonly logFile: string;
  readonly env: NodeJS.ProcessEnv;
  readonly token: AgyTokenFile;
}

export type AgyIsolatedHomeResult<T> =
  | { readonly kind: "no_token" }
  | { readonly kind: "conflict" }
  | { readonly kind: "changed"; readonly tokenKey?: string }
  | { readonly kind: "ok"; readonly value: T; readonly tokenKey: string; readonly postVerified?: boolean };

export type AgyExecFn = typeof execCli;

export interface ProbeAgyUsageOptions {
  readonly executable: string;
  readonly appDataDir: string;
  readonly builtIn: boolean;
  readonly baseEnv: NodeJS.ProcessEnv;
  readonly platform?: NodeJS.Platform;
  readonly proxyEnv?: Record<string, string>;
  readonly timeoutMs?: number;
  readonly deadlineAt?: number;
  readonly verifyDir?: () => Promise<AgyVerifiedDirIdentity | void>;
  /** Pre-verified directory identity for attempt 0 (retries and post-subprocess checks still call `verifyDir`). */
  readonly initialIdentity?: AgyVerifiedDirIdentity;
  readonly exec?: AgyExecFn;
}

export type AgyUsageProbeResult =
  | { readonly kind: "ok"; readonly weekly: CliAccountWeeklyWindow[]; readonly tokenKey?: string; readonly postVerified?: boolean }
  | { readonly kind: "no_token" }
  | { readonly kind: "conflict" }
  | { readonly kind: "unauth"; readonly tokenKey?: string; readonly postVerified?: boolean }
  | { readonly kind: "unsupported"; readonly tokenKey?: string; readonly postVerified?: boolean }
  | { readonly kind: "failed"; readonly tokenKey?: string; readonly postVerified?: boolean }
  | { readonly kind: "changed"; readonly tokenKey?: string };

/** Computes the remaining timeout in ms bounded by `capMs` and `deadlineAt - reserveMs`,
 * or `null` when less than 1_000 ms remains. */
export function remainingTimeoutMs(
  deadlineAt: number | undefined,
  capMs: number,
  reserveMs = 500,
): number | null {
  if (deadlineAt === undefined) return capMs;
  const rem = Math.min(capMs, deadlineAt - Date.now() - reserveMs);
  return rem < MIN_REMAINING_TIMEOUT_MS ? null : Math.floor(rem);
}

/** Removes a temporary directory with bounded retries. If removal still fails (e.g. a
 * transient Windows handle lock on `cwd`), attempts to remove `sensitiveFiles` individually. */
export async function removeDirBestEffort(
  dir: string,
  sensitiveFiles: readonly string[] = [],
): Promise<void> {
  try {
    await rm(dir, { recursive: true, force: true, maxRetries: 4, retryDelay: 50 });
    return;
  } catch {
    // Fall through to remove staged credential files individually.
  }
  for (const file of sensitiveFiles) {
    if (!file) continue;
    await rm(file, { force: true, maxRetries: 4, retryDelay: 50 }).catch(() => {});
  }
}

/** Environment overrides that force file-backed token storage for non-built-in `agy` profiles. */
export function agyIsolationEnv(
  geminiDir: string,
  appDataDir: string,
  baseEnv: NodeJS.ProcessEnv,
  platform: NodeJS.Platform = process.platform,
): Record<string, string> {
  return {
    GEMINI_HOME: geminiDir,
    ANTIGRAVITY_CLI_CONFIG_DIR: appDataDir,
    AGY_CLI_FORCE_FILE_TOKEN_STORAGE: "1",
    // Keep legacy 1.5.15 hints alongside AGY_CLI_FORCE_FILE_TOKEN_STORAGE.
    AGY_ACP_FORCE_FILE_STORAGE: "1",
    SSH_CONNECTION: getEnvVar(baseEnv, "SSH_CONNECTION", platform) || DEFAULT_SSH_CONNECTION,
  };
}

/** Whether `AGY_UNIFIED_LOGIN` permits unified session credentials (`""`, `"1"`, `"true"`, `"on"`). */
export function allowAgyUnifiedLogin(
  env: NodeJS.ProcessEnv,
  platform: NodeJS.Platform = process.platform,
): boolean {
  const raw = (getEnvVar(env, "AGY_UNIFIED_LOGIN", platform) ?? "").trim().toLowerCase();
  return raw === "" || raw === "1" || raw === "true" || raw === "on";
}

async function inspectMarker(markerPath: string): Promise<"present" | "missing" | "invalid"> {
  try {
    const st = await lstat(markerPath);
    return !st.isSymbolicLink() && st.isFile() && st.nlink <= 1 ? "present" : "invalid";
  } catch (err) {
    return (err as NodeJS.ErrnoException | null)?.code === "ENOENT" ? "missing" : "invalid";
  }
}

/** Reads and validates the active `agy` OAuth token file without leaking its contents.
 * Uses `lstat` + `open(O_RDONLY | O_NOFOLLOW)` + `fstat` identity verification + bounded reads,
 * rejects symlinks, hardlinks, and empty JSON objects `{}`, and never falls back to legacy when
 * unified login is enabled and the marker is present or unreadable/invalid. */
export async function readAgyTokenFile(
  appDataDir: string,
  env: NodeJS.ProcessEnv = process.env,
  platform: NodeJS.Platform = process.platform,
): Promise<AgyTokenFile | null> {
  if (!appDataDir) return null;
  try {
    const dirStat = await lstat(appDataDir);
    if (!dirStat.isDirectory()) return null;

    let unified = false;
    if (allowAgyUnifiedLogin(env, platform)) {
      const marker = await inspectMarker(path.join(appDataDir, AGY_UNIFIED_MARKER_FILE));
      if (marker === "invalid") return null;
      unified = marker === "present";
    }

    const fileName = unified ? AGY_UNIFIED_TOKEN_FILE : AGY_LEGACY_TOKEN_FILE;
    const filePath = path.join(appDataDir, fileName);
    const lst = await lstat(filePath);
    if (
      lst.isSymbolicLink()
      || !lst.isFile()
      || lst.nlink > 1
      || lst.size <= 0
      || lst.size > AGY_MAX_TOKEN_BYTES
    ) {
      return null;
    }

    const openFlags = fsConstants.O_RDONLY | (typeof fsConstants.O_NOFOLLOW === "number" ? fsConstants.O_NOFOLLOW : 0);
    const handle = await open(filePath, openFlags);
    try {
      const fst = await handle.stat();
      if (!fst.isFile() || fst.nlink > 1 || fst.size <= 0 || fst.size > AGY_MAX_TOKEN_BYTES) {
        return null;
      }
      if (lst.ino > 0 && (fst.dev !== lst.dev || fst.ino !== lst.ino)) {
        return null;
      }
      const limit = AGY_MAX_TOKEN_BYTES + 1;
      const chunkBuf = Buffer.allocUnsafe(Math.min(READ_CHUNK_BYTES, limit));
      const chunks: Buffer[] = [];
      let total = 0;
      while (total < limit) {
        const { bytesRead } = await handle.read(chunkBuf, 0, Math.min(chunkBuf.length, limit - total), null);
        if (bytesRead === 0) break;
        chunks.push(Buffer.from(chunkBuf.subarray(0, bytesRead)));
        total += bytesRead;
      }
      if (total === 0 || total > AGY_MAX_TOKEN_BYTES) return null;

      const raw = Buffer.concat(chunks, total).toString("utf8");
      const parsed: unknown = JSON.parse(raw);
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed) || Object.keys(parsed).length === 0) {
        return null;
      }
      const fingerprint = createHash("sha256").update(raw, "utf8").digest("hex");
      return {
        fileName,
        filePath,
        raw,
        fingerprint,
        unified,
        mtimeMs: fst.mtimeMs,
        ino: fst.ino,
        size: total,
      };
    } finally {
      await handle.close().catch(() => {});
    }
  } catch {
    return null;
  }
}

/** Runs `fn` against a throwaway `HOME`/`USERPROFILE` containing only the validated token file
 * for a non-built-in `agy` account (required because `agy usage` and `agy models` ignore
 * `--gemini-dir` / `--app-data-dir` and `ANTIGRAVITY_*` env vars). */
export async function withAgyIsolatedHome<T>(
  opts: AgyIsolatedHomeOptions,
  fn: (ctx: AgyIsolatedHomeContext) => Promise<T>,
): Promise<AgyIsolatedHomeResult<T>> {
  const platform = opts.platform ?? process.platform;
  let verifiedBefore: AgyVerifiedDirIdentity | undefined = opts.initialIdentity;
  if (verifiedBefore) {
    if (!(await reverifyAgyDirIdentity(opts.appDataDir, verifiedBefore, platform))) {
      return { kind: "conflict" };
    }
  } else if (opts.verifyDir) {
    try {
      const id = await opts.verifyDir();
      if (id) verifiedBefore = id;
    } catch {
      return { kind: "conflict" };
    }
  }
  const effectiveDir = verifiedBefore?.effectiveReal ?? opts.appDataDir;
  const token = await readAgyTokenFile(effectiveDir, opts.baseEnv, platform);
  if (!token) return { kind: "no_token" };
  const tokenKey = `${token.fileName}:${token.fingerprint}`;

  const home = await mkdtemp(path.join(os.tmpdir(), "nexbot-agy-"));
  const sensitiveFiles: string[] = [];
  try {
    const geminiDir = path.join(home, ".gemini");
    const cliDir = path.join(geminiDir, "antigravity-cli");
    if (process.platform !== "win32") await chmod(home, 0o700);
    await mkdir(cliDir, { recursive: true, mode: 0o700 });
    if (process.platform !== "win32") {
      await chmod(geminiDir, 0o700);
      await chmod(cliDir, 0o700);
    }
    const stagedToken = path.join(cliDir, token.fileName);
    sensitiveFiles.push(stagedToken);
    await writeFile(stagedToken, token.raw, { encoding: "utf8", mode: 0o600 });
    if (process.platform !== "win32") await chmod(stagedToken, 0o600);
    if (token.unified) {
      const stagedMarker = path.join(cliDir, AGY_UNIFIED_MARKER_FILE);
      sensitiveFiles.push(stagedMarker);
      await writeFile(stagedMarker, "", { encoding: "utf8", mode: 0o600 });
      if (process.platform !== "win32") await chmod(stagedMarker, 0o600);
    }

    const env: NodeJS.ProcessEnv = { ...opts.baseEnv };
    stripEnvVars(env, HOST_AUTH_STRIP_ENV_VARS, platform);
    mergeProxyEnv(env, opts.proxyEnv, platform);

    const overrides: Record<string, string> = {
      HOME: home,
      USERPROFILE: home,
      AGY_CLI_FORCE_FILE_TOKEN_STORAGE: "1",
      AGY_ACP_FORCE_FILE_STORAGE: "1",
      SSH_CONNECTION: getEnvVar(opts.baseEnv, "SSH_CONNECTION", platform) || DEFAULT_SSH_CONNECTION,
      AGY_CLI_DISABLE_AUTO_UPDATE: "true",
    };
    if (platform !== "win32") {
      const hostHome = getEnvVar(opts.baseEnv, "HOME", platform);
      if (hostHome) {
        if (!getEnvVar(opts.baseEnv, "MISE_CONFIG_DIR", platform)) {
          const xdgConfig = getEnvVar(opts.baseEnv, "XDG_CONFIG_HOME", platform);
          overrides.MISE_CONFIG_DIR = `${xdgConfig || `${hostHome}/.config`}/mise`;
        }
        if (!getEnvVar(opts.baseEnv, "MISE_DATA_DIR", platform)) {
          const xdgData = getEnvVar(opts.baseEnv, "XDG_DATA_HOME", platform);
          overrides.MISE_DATA_DIR = `${xdgData || `${hostHome}/.local/share`}/mise`;
        }
      }
    }
    assignEnvVars(env, overrides, platform);

    const value = await fn({
      home,
      logFile: path.join(home, "agy.log"),
      env,
      token,
    });

    let effectiveAfter = effectiveDir;
    let postVerified = false;
    if (opts.verifyDir) {
      try {
        const verifiedAfter = await opts.verifyDir();
        if (verifiedBefore || verifiedAfter) {
          if (!sameAgyDirIdentity(verifiedBefore, verifiedAfter ?? undefined)) {
            return { kind: "conflict" };
          }
          effectiveAfter = verifiedAfter!.effectiveReal;
        }
        postVerified = true;
      } catch {
        return { kind: "conflict" };
      }
    }
    const after = await readAgyTokenFile(effectiveAfter, opts.baseEnv, platform);
    if (!after || after.fileName !== token.fileName || after.fingerprint !== token.fingerprint) {
      return {
        kind: "changed",
        ...(after ? { tokenKey: `${after.fileName}:${after.fingerprint}` } : {}),
      };
    }
    return { kind: "ok", value, tokenKey, ...(postVerified ? { postVerified: true } : {}) };
  } finally {
    await removeDirBestEffort(home, sensitiveFiles);
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isWeeklyWindow(label: unknown, minutes: unknown): boolean {
  const s = typeof label === "string" ? label.trim().toLowerCase() : "";
  if (s === "weekly" || s === "7d" || s.includes("week") || s.includes("7_day") || s.includes("7day")) return true;
  return typeof minutes === "number" && Number.isFinite(minutes) && Math.abs(minutes - 10_080) <= 120;
}

function clampFraction(raw: number): number | null {
  if (!Number.isFinite(raw)) return null;
  return Math.max(0, Math.min(100, Math.round(raw * 10_000) / 100));
}

function toEpochMs(raw: unknown): number | undefined {
  if (typeof raw === "number" && Number.isFinite(raw) && raw > 0) {
    const ms = raw > 1e12 ? Math.round(raw) : Math.round(raw * 1000);
    return Number.isSafeInteger(ms) && ms > 0 ? ms : undefined;
  }
  if (typeof raw === "string" && raw.trim()) {
    const parsed = Date.parse(raw);
    if (!Number.isFinite(parsed) || parsed <= 0) return undefined;
    const ms = Math.round(parsed);
    return Number.isSafeInteger(ms) && ms > 0 ? ms : undefined;
  }
  return undefined;
}

function resolveProvider(groupName: unknown, bucketId: unknown): string | undefined {
  if (typeof groupName === "string") {
    const cleaned = groupName
      .trim()
      .replace(/^(gemini|claude and gpt)\s+models$/i, "$1")
      .replaceAll("\0", "")
      .slice(0, CLI_ACCOUNT_LIMITS.provider)
      .trim();
    if (cleaned) return cleaned;
  }
  if (typeof bucketId === "string") {
    const id = bucketId.trim();
    if (/^gemini-/i.test(id)) return "Gemini";
    if (/^3p-/i.test(id)) return "Claude and GPT";
  }
  return undefined;
}

/** Parses `agy usage --json` nested `command.data.groups[].buckets[]` output.
 * Returns `null` when the payload does not match the expected `SUCCESS` schema. */
export function parseAgyUsageOutput(stdout: string, observedAt = Date.now()): CliAccountWeeklyWindow[] | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(stdout);
  } catch {
    return null;
  }
  if (!isRecord(parsed) || parsed.status !== "SUCCESS") return null;
  const command = parsed.command;
  if (!isRecord(command) || command.name !== "usage") return null;
  const data = command.data;
  if (!isRecord(data) || !Array.isArray(data.groups)) return null;

  const out: CliAccountWeeklyWindow[] = [];
  const seen = new Set<string>();
  const base = Number.isFinite(observedAt) ? Math.round(observedAt) : Date.now();
  const sampleAt = Number.isSafeInteger(base) && base >= 0
    ? base
    : Math.min(Number.MAX_SAFE_INTEGER, Math.max(0, Math.round(Date.now())));

  for (let groupIdx = 0; groupIdx < data.groups.length; groupIdx += 1) {
    const group = data.groups[groupIdx];
    if (!isRecord(group) || !Array.isArray(group.buckets)) continue;
    const rawGroup = typeof group.name === "string" ? group.name.trim().toLowerCase() : "";
    for (let bucketIdx = 0; bucketIdx < group.buckets.length; bucketIdx += 1) {
      if (out.length >= CLI_ACCOUNT_LIMITS.weeklyWindows) return out;
      const bucket = group.buckets[bucketIdx];
      if (!isRecord(bucket)) continue;
      const label = bucket.window ?? bucket.label ?? bucket.windowKey;
      const mins = bucket.windowMinutes ?? bucket.window_minutes;
      if (!isWeeklyWindow(label, mins)) continue;
      const remaining = bucket.remaining_fraction ?? bucket.remainingFraction;
      if (typeof remaining !== "number" || !Number.isFinite(remaining) || remaining < 0 || remaining > 1) continue;
      const usedPercent = clampFraction(1 - remaining);
      if (usedPercent === null) continue;
      const rawBucket = typeof bucket.id === "string" ? bucket.id.trim().toLowerCase() : "";
      const key = rawGroup ? `g:${rawGroup}` : rawBucket ? `b:${rawBucket}` : `i:${groupIdx}:${bucketIdx}`;
      if (seen.has(key)) continue;
      seen.add(key);
      const provider = resolveProvider(group.name, bucket.id);
      const resetsAt = toEpochMs(bucket.reset_time ?? bucket.resetTime ?? bucket.resets_at ?? bucket.resetsAt);
      out.push({
        ...(provider ? { provider } : {}),
        usedPercent,
        ...(resetsAt !== undefined ? { resetsAt } : {}),
        observedAt: sampleAt,
      });
    }
  }
  return out;
}

function classifyAgyUsage(err: Error | null, stdout: string, stderr?: string): AgyUsageProbeResult {
  if (!err && stdout) {
    const weekly = parseAgyUsageOutput(stdout);
    if (weekly !== null) return { kind: "ok", weekly };
  }
  const combined = `${stdout ?? ""}\n${stderr ?? ""}`;
  if (AGY_UNAUTH_RE.test(combined)) return { kind: "unauth" };
  if (AGY_UNSUPPORTED_RE.test(combined)) return { kind: "unsupported" };
  return { kind: "failed" };
}

/** Runs `agy --log-file <log> usage --json` in a single invocation.
 * Built-in accounts keep the host `HOME` and keychain; non-built-in accounts run inside
 * `withAgyIsolatedHome` and never fall back to host credentials. */
export async function probeAgyUsage(opts: ProbeAgyUsageOptions): Promise<AgyUsageProbeResult> {
  const platform = opts.platform ?? process.platform;
  const capMs = opts.timeoutMs ?? AGY_USAGE_TIMEOUT_MS;
  const hasExternalDeadline = opts.deadlineAt !== undefined;
  const effectiveDeadline = opts.deadlineAt ?? (Date.now() + capMs);
  const budgetForAttempt = (attempt: number): number | null => {
    if (!hasExternalDeadline && attempt === 0) return capMs;
    return remainingTimeoutMs(effectiveDeadline, capMs);
  };
  const exec = opts.exec ?? execCli;

  const runOnce = (
    cwd: string,
    logFile: string,
    env: NodeJS.ProcessEnv,
    attempt: number,
    tokenKey?: string,
  ): Promise<AgyUsageProbeResult> => {
    const timeout = budgetForAttempt(attempt);
    if (timeout === null) {
      return Promise.resolve(
        attempt === 0
          ? { kind: "failed", ...(tokenKey ? { tokenKey } : {}) }
          : { kind: "changed", ...(tokenKey ? { tokenKey } : {}) },
      );
    }
    return new Promise((resolve) => {
      exec(
        opts.executable,
        ["--log-file", logFile, "usage", "--json"],
        { cwd, env, timeout, maxBuffer: 512 * 1024 },
        (err, stdout, stderr) => {
          const base = classifyAgyUsage(err, stdout ?? "", stderr);
          resolve(
            tokenKey && base.kind !== "no_token" && base.kind !== "conflict"
              ? { ...base, tokenKey }
              : base,
          );
        },
      );
    });
  };

  if (opts.builtIn) {
    if (budgetForAttempt(0) === null) return { kind: "failed" };
    const tempDir = await mkdtemp(path.join(os.tmpdir(), "nexbot-agy-probe-"));
    try {
      if (process.platform !== "win32") await chmod(tempDir, 0o700);
      const env: NodeJS.ProcessEnv = { ...opts.baseEnv };
      mergeProxyEnv(env, opts.proxyEnv, platform);
      assignEnvVars(env, { AGY_CLI_DISABLE_AUTO_UPDATE: "true" }, platform);
      return await runOnce(tempDir, path.join(tempDir, "agy.log"), env, 0);
    } finally {
      await removeDirBestEffort(tempDir);
    }
  }

  let lastTokenKey: string | undefined;
  for (let attempt = 0; attempt < 2; attempt += 1) {
    if (budgetForAttempt(attempt) === null) {
      return attempt === 0
        ? { kind: "failed" }
        : { kind: "changed", ...(lastTokenKey ? { tokenKey: lastTokenKey } : {}) };
    }
    const res = await withAgyIsolatedHome(
      {
        appDataDir: opts.appDataDir,
        baseEnv: opts.baseEnv,
        platform,
        proxyEnv: opts.proxyEnv,
        verifyDir: opts.verifyDir,
        ...(attempt === 0 && opts.initialIdentity ? { initialIdentity: opts.initialIdentity } : {}),
      },
      ({ home, logFile, env, token }) =>
        runOnce(home, logFile, env, attempt, `${token.fileName}:${token.fingerprint}`),
    );
    if (res.kind === "ok") {
      if (
        res.postVerified
        && res.value.kind !== "no_token"
        && res.value.kind !== "conflict"
        && res.value.kind !== "changed"
      ) {
        return { ...res.value, postVerified: true };
      }
      return res.value;
    }
    if (res.kind === "no_token") return { kind: "no_token" };
    if (res.kind === "conflict") return { kind: "conflict" };
    lastTokenKey = res.tokenKey ?? lastTokenKey;
  }
  return { kind: "changed", ...(lastTokenKey ? { tokenKey: lastTokenKey } : {}) };
}
