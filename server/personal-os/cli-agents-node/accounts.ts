// Per-device CLI account registry, directory resolution, status checks,
// and environment builders for Codex, Claude Code, and Antigravity CLI.
import { randomBytes } from "node:crypto";
import { existsSync, realpathSync } from "node:fs";
import { lstat, mkdir, readFile, realpath, stat } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import {
  CLI_ACCOUNT_ENGINES,
  CLI_ACCOUNT_LIMITS,
  defaultCliAccountId,
  isCliAccountEngine,
  type CliAccountEngine,
  type CliAccountStatus,
  type CliAccountUpsertInput,
  type CliAccountView,
  type CliAccountWeeklyWindow,
  type CliEngine,
} from "../../../shared/cli-agents.ts";
import { execCli } from "../../procs.ts";
import {
  CodexShadowHomeError,
  codexShadowLaunchArgs,
  materializeCodexShadowHome,
  normalizeFsKey,
  resolveCodexHomeLayout,
  type CodexHomeLayout,
} from "./codex-shadow-home.ts";
import type { CliLocalStore, StoredAccountRow } from "./local-store.ts";

/** Host Claude Code session env vars that must not leak into spawned Claude accounts. */
export const CLAUDE_STRIP_ENV_VARS = [
  "CLAUDECODE",
  "CLAUDE_CODE_SESSION_ID",
  "CLAUDE_CODE_HOST_SESSION_ID",
  "CLAUDE_CODE_CHILD_SESSION",
  "CLAUDE_CODE_SESSION_ATTENDED",
  "CLAUDE_CODE_MESSAGING_SOCKET",
  "CLAUDE_CODE_MESSAGING_TOKEN",
  "CLAUDE_CODE_EXECPATH",
  "CLAUDE_CODE_DESKTOP_APP_VERSION",
  "CLAUDE_EFFORT",
  "CLAUDE_PID",
  "CLAUDE_AGENT_SDK_VERSION",
  "ELECTRON_RUN_AS_NODE",
] as const;

/** Host auth override env vars stripped when running a non-built-in isolated account. */
export const HOST_AUTH_STRIP_ENV_VARS = [
  "ANTHROPIC_API_KEY",
  "ANTHROPIC_AUTH_TOKEN",
  "CLAUDE_CODE_OAUTH_TOKEN",
  "OPENAI_API_KEY",
  "OPENAI_BASE_URL",
  "CODEX_API_KEY",
  "GEMINI_API_KEY",
  "GOOGLE_API_KEY",
  "GOOGLE_APPLICATION_CREDENTIALS",
  "CLAUDE_CONFIG_DIR",
  "CODEX_HOME",
  "ANTIGRAVITY_CLI_CONFIG_DIR",
  "GEMINI_HOME",
] as const;

const PRIVATE_CREDENTIAL_FILES = [
  "auth.json",
  ".credentials.json",
  "oauth_creds.json",
  "credentials.json",
] as const;

/** Deletes matching env var names (case-insensitively on Windows). */
export function stripEnvVars(env: NodeJS.ProcessEnv, names: readonly string[], platform: NodeJS.Platform): void {
  if (platform === "win32") {
    const lower = new Set(names.map((n) => n.toLowerCase()));
    for (const key of Object.keys(env)) {
      if (lower.has(key.toLowerCase())) delete env[key];
    }
    return;
  }
  for (const key of names) delete env[key];
}

/** Assigns `overrides` into `env`, removing any differently-cased collisions on Windows first. */
export function assignEnvVars(env: Record<string, string | undefined>, overrides: Record<string, string>, platform: NodeJS.Platform): void {
  const keys = Object.keys(overrides);
  if (platform === "win32" && keys.length > 0) {
    stripEnvVars(env, keys, platform);
  }
  Object.assign(env, overrides);
}

const WINDOWS_RESERVED_NAME = /^(?:con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³]|conin\$|conout\$)(?:\..*)?$/i;
const PROBE_CACHE_MS = 5 * 60_000;
const PROBE_CONCURRENCY = 3;

function assertSafeLocalDir(raw: string, homedir: string, platform: NodeJS.Platform): string {
  const trimmed = raw.trim();
  // oxlint-disable-next-line eslint/no-control-regex
  if (!trimmed || /[\0-\x1f\x7f]/.test(trimmed)) {
    throw new AccountConfigError("invalid", "目录路径无效");
  }
  if (/^[\\/]{2}/.test(trimmed)) {
    throw new AccountConfigError("invalid", "不支持网络路径或设备路径");
  }
  const expanded = expandTilde(trimmed, homedir, platform);
  const api = platform === "win32" ? path.win32 : path.posix;
  if (!api.isAbsolute(expanded)) {
    throw new AccountConfigError("invalid", "请输入本机绝对路径");
  }
  const resolved = api.resolve(expanded);
  if (/^[\\/]{2}/.test(resolved)) {
    throw new AccountConfigError("invalid", "不支持网络路径或设备路径");
  }
  if (platform === "win32") {
    if (!/^[A-Za-z]:[\\/]/.test(resolved) || resolved.slice(2).includes(":")) {
      throw new AccountConfigError("invalid", "目录路径无效");
    }
    const segments = resolved.slice(3).split(/[\\/]+/).filter(Boolean);
    if (segments.some((seg) => WINDOWS_RESERVED_NAME.test(seg))) {
      throw new AccountConfigError("invalid", "目录路径包含系统保留名称");
    }
  }
  return resolved;
}

function isFsMissingError(err: unknown): boolean {
  const code = (err as NodeJS.ErrnoException | null)?.code;
  return code === "ENOENT" || code === "ENOTDIR";
}

/** Resolves the realpath of the deepest existing ancestor + remaining suffix + optional device/inode identity. */
async function canonicalDirIdentity(target: string, platform: NodeJS.Platform): Promise<{ key: string; fsId?: string }> {
  const api = platform === "win32" ? path.win32 : path.posix;
  let current = api.resolve(target);
  const tail: string[] = [];
  let fsId: string | undefined;
  try {
    const targetStat = await stat(current);
    if (targetStat.ino > 0) fsId = `${targetStat.dev}:${targetStat.ino}`;
  } catch (err) {
    if (!isFsMissingError(err)) {
      throw new AccountConfigError("conflict", "无法校验账号目录状态");
    }
  }
  while (true) {
    try {
      const real = await realpath(current);
      const joined = tail.length ? api.join(real, ...tail.reverse()) : real;
      return { key: normalizeFsKey(joined, platform), fsId };
    } catch (err) {
      if (!isFsMissingError(err)) {
        throw new AccountConfigError("conflict", "无法校验账号目录真实路径");
      }
      const parent = api.dirname(current);
      if (parent === current) break;
      tail.push(api.basename(current));
      current = parent;
    }
  }
  return { key: normalizeFsKey(target, platform), fsId };
}

function identitiesMatch(a: { key: string; fsId?: string }, b: { key: string; fsId?: string }): boolean {
  if (a.key === b.key) return true;
  return Boolean(a.fsId && b.fsId && a.fsId === b.fsId);
}

export interface ResolvedAccount {
  readonly row: StoredAccountRow;
  /** The effective config directory for the CLI (literal path, not realpath-rewritten). */
  readonly effectiveDir: string;
  /** For Antigravity custom accounts, the `--gemini-dir` root (parent of `antigravity-cli`). */
  readonly agyGeminiDir?: string;
  /** For Codex accounts, the direct or shadow-home layout. */
  readonly codexLayout?: CodexHomeLayout;
  /** Session continuation identity: same key allows native resume across accounts. */
  readonly continuationKey: string;
  /** Compact user-facing path label; empty string means managed auto directory. */
  readonly dirLabel: string;
  /** True when `effectiveDir` lives under the node's managed directory. */
  readonly managed: boolean;
}

export class AccountConfigError extends Error {
  constructor(
    readonly code: "invalid" | "conflict" | "not_found",
    message: string,
  ) {
    super(message);
  }
}

export function expandTilde(value: string, homedir: string, platform: NodeJS.Platform): string {
  const api = platform === "win32" ? path.win32 : path.posix;
  const trimmed = value.trim();
  if (trimmed === "~") return homedir;
  if (trimmed.startsWith("~/") || trimmed.startsWith("~\\")) {
    return api.join(homedir, trimmed.slice(2));
  }
  return trimmed;
}

function defaultEngineDir(engine: CliAccountEngine, homedir: string, env: NodeJS.ProcessEnv, platform: NodeJS.Platform): string {
  const api = platform === "win32" ? path.win32 : path.posix;
  if (engine === "codex") {
    return env.CODEX_HOME?.trim() ? api.resolve(env.CODEX_HOME.trim()) : api.join(homedir, ".codex");
  }
  if (engine === "claude") {
    return env.CLAUDE_CONFIG_DIR?.trim() ? api.resolve(env.CLAUDE_CONFIG_DIR.trim()) : api.join(homedir, ".claude");
  }
  return env.ANTIGRAVITY_CLI_CONFIG_DIR?.trim()
    ? api.resolve(env.ANTIGRAVITY_CLI_CONFIG_DIR.trim())
    : api.join(homedir, ".gemini", "antigravity-cli");
}

function compactDirLabel(raw: string, homedir: string, platform: NodeJS.Platform): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  const homeNorm = normalizeFsKey(homedir, platform);
  const resolved = expandTilde(trimmed, homedir, platform);
  const norm = normalizeFsKey(resolved, platform);
  if (norm === homeNorm) return "~";
  const prefix = homeNorm + (platform === "win32" ? "\\" : "/");
  if (norm.startsWith(prefix)) {
    const rest = resolved.slice(resolved.length - (norm.length - prefix.length));
    return `~/${rest.replace(/\\/g, "/")}`;
  }
  return trimmed;
}

function safeRealPath(dir: string): string {
  try {
    return realpathSync(dir);
  } catch {
    return dir;
  }
}

export interface AccountManagerOptions {
  store: CliLocalStore;
  dataDir: string;
  platform?: NodeJS.Platform;
  homedir?: string;
  env?: NodeJS.ProcessEnv;
  findCli: (engine: CliEngine) => Promise<string | null>;
  onChanged?: (accounts: CliAccountView[]) => void;
  probeQuota?: (resolved: ResolvedAccount, executable: string | null) => Promise<CliAccountWeeklyWindow[] | undefined>;
}

interface CachedRuntime {
  status: CliAccountStatus;
  statusDetail?: string;
  weekly?: CliAccountWeeklyWindow[];
  probedAt?: number;
  lastVerifiedOkAt?: number;
}

export class CliAccountManager {
  private readonly platform: NodeJS.Platform;
  private readonly homedir: string;
  private readonly env: NodeJS.ProcessEnv;
  private readonly runtime = new Map<string, CachedRuntime>();
  private readonly inFlightProbes = new Map<string, { version: number; includeQuota: boolean; promise: Promise<CliAccountView> }>();
  private readonly accountVersions = new Map<string, number>();
  private readonly probeSeq = new Map<string, number>();
  private configLock: Promise<unknown> = Promise.resolve();
  private resolvedCache: ResolvedAccount[] | null = null;
  private readonly pathApi: typeof path.posix | typeof path.win32;

  constructor(private readonly options: AccountManagerOptions) {
    this.platform = options.platform ?? process.platform;
    this.homedir = options.homedir ?? os.homedir();
    this.env = options.env ?? process.env;
    this.pathApi = this.platform === "win32" ? path.win32 : path.posix;
    for (const engine of CLI_ACCOUNT_ENGINES) {
      this.options.store.ensureBuiltInAccount(engine, defaultCliAccountId(engine), engine === "codex");
    }
  }

  private managedRoot(engine: CliAccountEngine, id: string, leaf: "shadow" | "home"): string {
    return this.pathApi.join(this.options.dataDir, "cli-accounts", engine, id, leaf);
  }

  resolveRow(row: StoredAccountRow): ResolvedAccount {
    const engine = row.engine as CliAccountEngine;
    if (engine === "codex") {
      if (row.builtIn) {
        const dir = defaultEngineDir("codex", this.homedir, this.env, this.platform);
        const layout = resolveCodexHomeLayout({ sharedHome: dir, platform: this.platform });
        return {
          row,
          effectiveDir: layout.effectiveHomePath,
          codexLayout: layout,
          continuationKey: layout.continuationKey,
          dirLabel: compactDirLabel(dir, this.homedir, this.platform),
          managed: false,
        };
      }
      if (row.sharedHome) {
        const sharedHome = row.mainDir.trim()
          ? expandTilde(row.mainDir, this.homedir, this.platform)
          : defaultEngineDir("codex", this.homedir, this.env, this.platform);
        const managed = !row.configDir.trim();
        const shadowHome = managed
          ? this.managedRoot("codex", row.id, "shadow")
          : expandTilde(row.configDir, this.homedir, this.platform);
        const layout = resolveCodexHomeLayout({ sharedHome, shadowHome, platform: this.platform });
        return {
          row,
          effectiveDir: layout.effectiveHomePath,
          codexLayout: layout,
          continuationKey: layout.continuationKey,
          dirLabel: managed ? "" : compactDirLabel(row.configDir, this.homedir, this.platform),
          managed,
        };
      }
      const managed = !row.configDir.trim();
      const dir = managed
        ? this.managedRoot("codex", row.id, "home")
        : expandTilde(row.configDir, this.homedir, this.platform);
      const layout = resolveCodexHomeLayout({ sharedHome: dir, platform: this.platform });
      return {
        row,
        effectiveDir: layout.effectiveHomePath,
        codexLayout: layout,
        continuationKey: layout.continuationKey,
        dirLabel: managed ? "" : compactDirLabel(row.configDir, this.homedir, this.platform),
        managed,
      };
    }

    if (engine === "claude") {
      const managed = !row.builtIn && !row.configDir.trim();
      const effectiveDir = row.builtIn
        ? defaultEngineDir("claude", this.homedir, this.env, this.platform)
        : managed
          ? this.managedRoot("claude", row.id, "home")
          : this.pathApi.resolve(expandTilde(row.configDir, this.homedir, this.platform));
      // Use realpath only for continuation key so symlinks share resume group,
      // while keeping the literal path for spawn/Keychain lookup.
      const canonical = safeRealPath(effectiveDir);
      return {
        row,
        effectiveDir,
        continuationKey: `claude:home:${normalizeFsKey(canonical, this.platform)}`,
        dirLabel: managed ? "" : compactDirLabel(effectiveDir, this.homedir, this.platform),
        managed,
      };
    }

    // Antigravity CLI: 1.5 joins `--app-data-dir` beneath `--gemini-dir`, and requires
    // SSH_CONNECTION + AGY_ACP_FORCE_FILE_STORAGE=1 for per-profile credential isolation.
    if (row.builtIn) {
      const effectiveDir = defaultEngineDir("agy", this.homedir, this.env, this.platform);
      return {
        row,
        effectiveDir,
        continuationKey: `agy:home:${normalizeFsKey(effectiveDir, this.platform)}`,
        dirLabel: compactDirLabel(effectiveDir, this.homedir, this.platform),
        managed: false,
      };
    }
    const managed = !row.configDir.trim();
    const agyGeminiDir = managed
      ? this.managedRoot("agy", row.id, "home")
      : this.pathApi.resolve(expandTilde(row.configDir, this.homedir, this.platform));
    const effectiveDir = this.pathApi.join(agyGeminiDir, "antigravity-cli");
    return {
      row,
      effectiveDir,
      agyGeminiDir,
      continuationKey: `agy:home:${normalizeFsKey(effectiveDir, this.platform)}`,
      dirLabel: managed ? "" : compactDirLabel(row.configDir, this.homedir, this.platform),
      managed,
    };
  }

  resolveById(id: string | undefined, engine: CliEngine): ResolvedAccount | null {
    if (!isCliAccountEngine(engine)) return null;
    if (id) {
      const row = this.options.store.getAccount(id);
      if (row && row.engine === engine) return this.resolveRow(row);
      return null;
    }
    const rows = this.options.store.listAccounts().filter((r) => r.engine === engine);
    const chosen = rows.find((r) => r.isDefault) ?? rows[0];
    return chosen ? this.resolveRow(chosen) : null;
  }

  allResolved(engine?: CliAccountEngine): ResolvedAccount[] {
    if (!this.resolvedCache) {
      this.resolvedCache = this.options.store
        .listAccounts()
        .filter((r) => isCliAccountEngine(r.engine))
        .map((r) => this.resolveRow(r));
    }
    return engine ? this.resolvedCache.filter((a) => a.row.engine === engine) : this.resolvedCache;
  }

  accountVersion(id: string): number {
    return this.accountVersions.get(id) ?? 0;
  }

  private bumpAccountVersion(id: string): number {
    const next = (this.accountVersions.get(id) ?? 0) + 1;
    this.accountVersions.set(id, next);
    return next;
  }

  private invalidateCache(accountId?: string): void {
    this.resolvedCache = null;
    if (accountId) this.bumpAccountVersion(accountId);
  }

  private withConfigLock<T>(fn: () => Promise<T>): Promise<T> {
    const prev = this.configLock;
    const next = prev.catch(() => undefined).then(fn);
    this.configLock = next;
    const noop = () => undefined;
    void next.then(noop, noop);
    return next;
  }

  /** Match a scanned session `configDir` back to an account id using cached resolved list. */
  matchByConfigDir(engine: CliEngine, configDir: string): string | undefined {
    const res = this.matchByConfigDirStrict(engine, configDir);
    if (res.kind === "unique") return res.account.row.id;
    if (res.kind === "ambiguous") return (res.accounts.find((a) => a.row.isDefault) ?? res.accounts[0]).row.id;
    return undefined;
  }

  /** Strict match that merges effectiveDir and sharedHomePath candidates by account id
   * so a built-in default Codex home never shadows a custom shared-home account. */
  matchByConfigDirStrict(
    engine: CliEngine,
    configDir: string,
  ): { kind: "unique"; account: ResolvedAccount } | { kind: "ambiguous"; accounts: ResolvedAccount[] } | { kind: "none" } {
    if (!isCliAccountEngine(engine) || !configDir) return { kind: "none" };
    const target = normalizeFsKey(configDir, this.platform);
    const list = this.allResolved(engine);
    const matched = new Map<string, ResolvedAccount>();
    for (const acc of list) {
      if (normalizeFsKey(acc.effectiveDir, this.platform) === target) {
        matched.set(acc.row.id, acc);
      } else if (engine === "codex" && acc.codexLayout && normalizeFsKey(acc.codexLayout.sharedHomePath, this.platform) === target) {
        matched.set(acc.row.id, acc);
      }
    }
    if (matched.size === 0) return { kind: "none" };
    if (matched.size === 1) return { kind: "unique", account: [...matched.values()][0] };
    return { kind: "ambiguous", accounts: [...matched.values()] };
  }

  /** Deduplicated roots for SessionDiscovery (never double-scans Codex shadow homes; preserves standard dirs). */
  discoveryRoots(): { claudeDirs: string[]; codexHomes: string[]; agyDirs: string[] } {
    const dedup = (dirs: string[]) => {
      const seen = new Set<string>();
      const out: string[] = [];
      for (const dir of dirs) {
        const key = normalizeFsKey(dir, this.platform);
        if (seen.has(key)) continue;
        seen.add(key);
        out.push(dir);
      }
      return out;
    };
    const claudeDirs = dedup([
      ...this.allResolved("claude").map((a) => a.effectiveDir),
      this.pathApi.join(this.homedir, ".claude"),
    ]);
    const codexHomes = dedup([
      ...this.allResolved("codex").map((a) => a.codexLayout?.sharedHomePath ?? a.effectiveDir),
      this.pathApi.join(this.homedir, ".codex"),
    ]);
    const agyDirs = dedup([
      ...this.allResolved("agy").map((a) => a.effectiveDir),
      this.pathApi.join(this.homedir, ".gemini", "antigravity-cli"),
    ]);
    return { claudeDirs, codexHomes, agyDirs };
  }

  /** Build an isolated environment for spawning/probing/authenticating under this account. */
  buildIsolatedEnv(resolved: ResolvedAccount, baseEnv: NodeJS.ProcessEnv = this.env): NodeJS.ProcessEnv {
    const env: NodeJS.ProcessEnv = { ...baseEnv };
    if (resolved.row.engine === "claude") {
      stripEnvVars(env, CLAUDE_STRIP_ENV_VARS, this.platform);
    }
    if (!resolved.row.builtIn) {
      stripEnvVars(env, HOST_AUTH_STRIP_ENV_VARS, this.platform);
    }
    assignEnvVars(env, this.processEnv(resolved, baseEnv), this.platform);
    return env;
  }

  /** Build environment overrides for spawning the CLI under this account. */
  processEnv(resolved: ResolvedAccount, baseEnv: NodeJS.ProcessEnv = this.env): Record<string, string> {
    const engine = resolved.row.engine;
    if (engine === "codex") {
      const defaultDir = defaultEngineDir("codex", this.homedir, baseEnv, this.platform);
      if (normalizeFsKey(resolved.effectiveDir, this.platform) === normalizeFsKey(defaultDir, this.platform)) {
        return {};
      }
      return { CODEX_HOME: resolved.effectiveDir };
    }
    if (engine === "claude") {
      const defaultDir = defaultEngineDir("claude", this.homedir, baseEnv, this.platform);
      if (normalizeFsKey(resolved.effectiveDir, this.platform) === normalizeFsKey(defaultDir, this.platform)) {
        return {};
      }
      return { CLAUDE_CONFIG_DIR: resolved.effectiveDir };
    }
    if (engine === "agy" && resolved.agyGeminiDir) {
      return {
        GEMINI_HOME: resolved.agyGeminiDir,
        ANTIGRAVITY_CLI_CONFIG_DIR: resolved.effectiveDir,
        AGY_ACP_FORCE_FILE_STORAGE: "1",
        SSH_CONNECTION: baseEnv.SSH_CONNECTION || "127.0.0.1 0 127.0.0.1 0",
      };
    }
    return {};
  }

  /** Extra CLI argv required for launching this account (e.g. Codex shadow marketplace override). */
  extraLaunchArgs(resolved: ResolvedAccount): string[] {
    if (resolved.row.engine === "codex" && resolved.codexLayout) {
      return codexShadowLaunchArgs(resolved.codexLayout, this.platform);
    }
    if (resolved.row.engine === "agy" && resolved.agyGeminiDir) {
      return ["--gemini-dir", resolved.agyGeminiDir, "--app-data-dir", "antigravity-cli"];
    }
    return [];
  }

  private async assertUniqueCanonicalDir(resolved: ResolvedAccount, excludeId?: string): Promise<void> {
    const targetId = await canonicalDirIdentity(resolved.effectiveDir, this.platform);
    const targetGeminiId = resolved.agyGeminiDir ? await canonicalDirIdentity(resolved.agyGeminiDir, this.platform) : null;
    const targetDirs = resolved.agyGeminiDir ? [resolved.effectiveDir, resolved.agyGeminiDir] : [resolved.effectiveDir];
    const targetFileIds = new Set<string>();
    const isMissingErr = (err: unknown): boolean => {
      const code = (err as NodeJS.ErrnoException | null)?.code;
      return code === "ENOENT" || code === "ENOTDIR";
    };
    for (const dir of targetDirs) {
      for (const file of PRIVATE_CREDENTIAL_FILES) {
        const full = this.pathApi.join(dir, file);
        let st;
        try {
          st = await lstat(full);
        } catch (err) {
          if (isMissingErr(err)) continue;
          throw new AccountConfigError("conflict", "无法校验账号凭据文件状态");
        }
        if (st.isSymbolicLink()) {
          throw new AccountConfigError("conflict", "账号凭据文件不能是符号链接");
        }
        if (st.ino > 0) targetFileIds.add(`${st.dev}:${st.ino}`);
      }
    }
    const allPeers = this.options.store.listAccounts().filter((r) => r.id !== excludeId && isCliAccountEngine(r.engine));
    for (const peer of allPeers) {
      const peerResolved = this.resolveRow(peer);
      const peerId = await canonicalDirIdentity(peerResolved.effectiveDir, this.platform);
      if (identitiesMatch(peerId, targetId)) {
        throw new AccountConfigError("conflict", `该目录已被「${peer.name}」使用`);
      }
      if (targetGeminiId && peerResolved.agyGeminiDir) {
        const gB = await canonicalDirIdentity(peerResolved.agyGeminiDir, this.platform);
        if (identitiesMatch(targetGeminiId, gB)) {
          throw new AccountConfigError("conflict", `该目录已被「${peer.name}」使用`);
        }
      }
      if (targetFileIds.size > 0) {
        const peerDirs = peerResolved.agyGeminiDir ? [peerResolved.effectiveDir, peerResolved.agyGeminiDir] : [peerResolved.effectiveDir];
        for (const dir of peerDirs) {
          for (const file of PRIVATE_CREDENTIAL_FILES) {
            let st;
            try {
              st = await stat(this.pathApi.join(dir, file));
            } catch (err) {
              if (isMissingErr(err)) continue;
              throw new AccountConfigError("conflict", "无法校验其他账号凭据文件状态");
            }
            if (st.ino > 0 && targetFileIds.has(`${st.dev}:${st.ino}`)) {
              throw new AccountConfigError("conflict", `账号凭据文件与「${peer.name}」冲突`);
            }
          }
        }
      }
    }
  }

  /** Prepare directory/shadow home on disk before launching or logging in. */
  async prepareForUse(resolved: ResolvedAccount): Promise<void> {
    if (!resolved.row.builtIn) {
      assertSafeLocalDir(resolved.effectiveDir, this.homedir, this.platform);
      if (resolved.agyGeminiDir) assertSafeLocalDir(resolved.agyGeminiDir, this.homedir, this.platform);
      if (resolved.codexLayout) assertSafeLocalDir(resolved.codexLayout.sharedHomePath, this.homedir, this.platform);
      await this.assertUniqueCanonicalDir(resolved, resolved.row.id);
    }
    if (resolved.row.engine === "codex" && resolved.codexLayout) {
      await materializeCodexShadowHome(resolved.codexLayout, this.platform);
      await mkdir(resolved.effectiveDir, { recursive: true });
      return;
    }
    if (resolved.row.engine === "agy" && resolved.agyGeminiDir) {
      await mkdir(resolved.agyGeminiDir, { recursive: true });
    }
    await mkdir(resolved.effectiveDir, { recursive: true });
  }

  listViews(): CliAccountView[] {
    return this.allResolved().map((resolved) => this.toView(resolved));
  }

  private toView(resolved: ResolvedAccount): CliAccountView {
    const rt = this.runtime.get(resolved.row.id);
    return {
      id: resolved.row.id,
      engine: resolved.row.engine as CliAccountEngine,
      name: resolved.row.name,
      builtIn: resolved.row.builtIn,
      isDefault: resolved.row.isDefault,
      sharedHome: resolved.row.sharedHome,
      continuationKey: resolved.continuationKey,
      dirLabel: resolved.dirLabel,
      status: rt?.status ?? "unknown",
      ...(rt?.statusDetail ? { statusDetail: rt.statusDetail } : {}),
      ...(rt?.weekly && rt.weekly.length > 0 ? { weekly: rt.weekly } : {}),
    };
  }

  emit(): void {
    this.options.onChanged?.(this.listViews());
  }

  async upsert(input: CliAccountUpsertInput, opts?: { onIdentityChange?: (accountId: string) => Promise<void> | void }): Promise<CliAccountView> {
    return this.withConfigLock(async () => {
      const name = input.name.trim();
      if (!name) throw new AccountConfigError("invalid", "请输入名称");
      const existing = input.id ? this.options.store.getAccount(input.id) : null;
      if (input.id && !existing) throw new AccountConfigError("not_found", "账号不存在");
      if (existing && existing.engine !== input.engine) throw new AccountConfigError("invalid", "不能更改运行工具");

      const allRows = this.options.store.listAccounts();
      if (!existing && allRows.length >= CLI_ACCOUNT_LIMITS.perDevice) {
        throw new AccountConfigError("conflict", `单台设备最多配置 ${CLI_ACCOUNT_LIMITS.perDevice} 个账号`);
      }
      const peers = allRows.filter((r) => r.engine === input.engine && r.id !== existing?.id);
      if (peers.some((r) => r.name.toLowerCase() === name.toLowerCase())) {
        throw new AccountConfigError("conflict", "已有同名账号");
      }

      const nextSharedHome = existing?.builtIn
        ? existing.sharedHome
        : input.engine === "codex"
          ? (input.sharedHome !== undefined ? input.sharedHome : (existing ? existing.sharedHome : true))
          : false;
      const nextMainDir = existing?.builtIn
        ? existing.mainDir
        : input.engine === "codex"
          ? (input.mainDir !== undefined ? input.mainDir.trim() : (existing?.mainDir ?? ""))
          : "";
      const nextConfigDir = existing?.builtIn
        ? existing.configDir
        : (input.configDir !== undefined ? input.configDir.trim() : (existing?.configDir ?? ""));

      // Validate any user-supplied local paths before touching the filesystem.
      if (!existing?.builtIn) {
        if (nextConfigDir) assertSafeLocalDir(nextConfigDir, this.homedir, this.platform);
        if (nextMainDir) assertSafeLocalDir(nextMainDir, this.homedir, this.platform);
      }

      const id = existing?.id ?? `acc_${randomBytes(6).toString("hex")}`;
      const candidate: StoredAccountRow = {
        id,
        engine: input.engine,
        name,
        builtIn: existing?.builtIn ?? false,
        isDefault: existing?.isDefault ?? false,
        sharedHome: nextSharedHome,
        mainDir: nextMainDir,
        configDir: nextConfigDir,
        createdAt: existing?.createdAt ?? Date.now(),
        updatedAt: Date.now(),
      };

      let resolved: ResolvedAccount;
      try {
        resolved = this.resolveRow(candidate);
      } catch (error) {
        if (error instanceof CodexShadowHomeError) throw new AccountConfigError("conflict", error.message);
        throw error;
      }

      const identityChanged = Boolean(
        existing
        && (existing.configDir !== candidate.configDir
          || existing.mainDir !== candidate.mainDir
          || existing.sharedHome !== candidate.sharedHome),
      );
      if (!candidate.builtIn) {
        await this.assertUniqueCanonicalDir(resolved, existing?.id);
        if (candidate.configDir) {
          let info = null;
          try {
            info = await stat(resolved.agyGeminiDir ?? resolved.effectiveDir);
          } catch (err) {
            if (!isFsMissingError(err)) throw new AccountConfigError("conflict", "无法校验账号目录状态");
          }
          if (info && !info.isDirectory()) {
            throw new AccountConfigError("invalid", "所选路径不是文件夹");
          }
        }
      }
      // Run identity-change guard (active session check & auth cancellation) BEFORE mutating any files on disk.
      if (identityChanged && opts?.onIdentityChange) {
        await opts.onIdentityChange(candidate.id);
      }
      if (!candidate.builtIn) {
        try {
          await this.prepareForUse(resolved);
        } catch (error) {
          if (error instanceof CodexShadowHomeError || error instanceof AccountConfigError) {
            throw new AccountConfigError("conflict", error.message);
          }
          throw new AccountConfigError("invalid", "无法准备账号目录");
        }
      }

      const saved = this.options.store.upsertAccount({
        id: candidate.id,
        engine: candidate.engine,
        name: candidate.name,
        builtIn: candidate.builtIn,
        sharedHome: candidate.sharedHome,
        mainDir: candidate.mainDir,
        configDir: candidate.configDir,
      });
      if (identityChanged) this.runtime.delete(saved.id);
      this.invalidateCache(saved.id);
      const view = await this.probeOne(this.resolveRow(saved), false, true);
      this.emit();
      return view;
    });
  }

  async remove(id: string): Promise<boolean> {
    return this.withConfigLock(async () => {
      const removed = this.options.store.removeAccount(id);
      if (!removed) throw new AccountConfigError("not_found", "无法移除默认或不存在的账号");
      this.runtime.delete(id);
      this.invalidateCache(id);
      this.emit();
      return true;
    });
  }

  async setDefault(id: string): Promise<boolean> {
    return this.withConfigLock(async () => {
      const row = this.options.store.getAccount(id);
      if (!row) throw new AccountConfigError("not_found", "账号不存在");
      this.options.store.setDefaultAccount(id);
      this.invalidateCache(id);
      this.emit();
      return true;
    });
  }

  markStatus(id: string, status: CliAccountStatus, statusDetail?: string): void {
    this.bumpAccountVersion(id);
    const prev = this.runtime.get(id);
    const at = Date.now();
    this.runtime.set(id, {
      ...prev,
      status,
      ...(statusDetail ? { statusDetail } : {}),
      ...(status === "ok" ? { probedAt: at, lastVerifiedOkAt: at } : { lastVerifiedOkAt: status === "unknown" ? prev?.lastVerifiedOkAt : undefined }),
    });
    this.emit();
  }

  updateWeekly(id: string, weekly: CliAccountWeeklyWindow[] | undefined): void {
    const prev = this.runtime.get(id);
    this.runtime.set(id, { status: prev?.status ?? "unknown", ...(prev?.statusDetail ? { statusDetail: prev.statusDetail } : {}), ...(weekly ? { weekly } : {}) });
  }

  async probeAll(opts: { id?: string; includeQuota?: boolean; emit?: boolean; force?: boolean } = {}): Promise<CliAccountView[]> {
    const targetIds = opts.id
      ? [opts.id]
      : this.allResolved().map((r) => r.row.id);
    let idx = 0;
    const worker = async () => {
      while (idx < targetIds.length) {
        const targetId = targetIds[idx++];
        const row = this.options.store.getAccount(targetId);
        if (!row || !isCliAccountEngine(row.engine)) continue;
        // Resolve directory and capture per-account version together at execution time.
        const resolved = this.resolveRow(row);
        await this.probeOne(resolved, opts.includeQuota === true, opts.force === true);
      }
    };
    const count = Math.min(PROBE_CONCURRENCY, targetIds.length);
    await Promise.all(Array.from({ length: count }, () => worker()));
    const views = this.listViews();
    if (opts.emit !== false) this.options.onChanged?.(views);
    return views;
  }

  async probeOne(resolved: ResolvedAccount, includeQuota: boolean, force = false): Promise<CliAccountView> {
    const id = resolved.row.id;
    const version = this.accountVersion(id);
    const existing = this.inFlightProbes.get(id);
    if (!force && existing && existing.version === version && (!includeQuota || existing.includeQuota)) {
      return existing.promise;
    }
    const prev = this.runtime.get(id);
    if (!force && prev?.probedAt && Date.now() - prev.probedAt < PROBE_CACHE_MS && (!includeQuota || prev.weekly !== undefined || prev.status !== "ok")) {
      return this.toView(resolved);
    }
    const seq = (this.probeSeq.get(id) ?? 0) + 1;
    this.probeSeq.set(id, seq);
    const promise = this.runProbeOne(resolved, includeQuota, version, seq);
    const entry = { version, includeQuota, promise };
    this.inFlightProbes.set(id, entry);
    const cleanup = () => {
      if (this.inFlightProbes.get(id) === entry) this.inFlightProbes.delete(id);
    };
    void promise.then(cleanup, cleanup);
    return promise;
  }

  private async runProbeOne(resolved: ResolvedAccount, includeQuota: boolean, version: number, seq: number): Promise<CliAccountView> {
    const id = resolved.row.id;
    const isStale = () => version !== this.accountVersion(id) || seq !== this.probeSeq.get(id) || !this.options.store.getAccount(id);
    const commitRuntime = (next: CachedRuntime): CliAccountView => {
      if (!isStale()) this.runtime.set(id, next);
      return this.toView(resolved);
    };
    const prev = this.runtime.get(id);
    const engine = resolved.row.engine as CliAccountEngine;
    const checkDir = resolved.agyGeminiDir ?? resolved.effectiveDir;
    const probedAt = Date.now();
    if (!resolved.row.builtIn && !resolved.managed && !existsSync(checkDir)) {
      return commitRuntime({ status: "missing", statusDetail: "目录不存在", probedAt });
    }

    // Resolve CLI executable BEFORE final directory/credential identity checks to minimize TOCTOU window.
    const executable = await this.options.findCli(engine);
    if (isStale()) return this.toView(resolved);

    if (!resolved.row.builtIn) {
      try {
        await this.assertUniqueCanonicalDir(resolved, id);
      } catch (error) {
        const msg = error instanceof Error ? error.message : "目录冲突";
        return commitRuntime({ status: "conflict", statusDetail: msg, probedAt });
      }
      if (isStale()) return this.toView(resolved);
    }

    if (engine === "codex" && resolved.codexLayout?.mode === "authOverlay") {
      try {
        await materializeCodexShadowHome(resolved.codexLayout, this.platform);
      } catch (error) {
        const msg = error instanceof Error ? error.message : "目录冲突";
        return commitRuntime({ status: "conflict", statusDetail: msg, probedAt });
      }
    }

    let status: CliAccountStatus = "unknown";
    let verifiedOk = false;

    if (engine === "codex") {
      status = await this.checkCodexAuth(resolved, executable);
      verifiedOk = status === "ok";
    } else if (engine === "claude") {
      status = await this.checkClaudeAuth(resolved, executable);
      verifiedOk = status === "ok";
    } else {
      const agyRes = await this.checkAgyAuth(resolved, executable, prev);
      status = agyRes.status;
      verifiedOk = agyRes.verified;
    }

    let weekly = status === "ok" ? prev?.weekly : undefined;
    if (status === "ok" && includeQuota && this.options.probeQuota && !isStale()) {
      try {
        const fresh = await this.options.probeQuota(resolved, executable);
        if (fresh !== undefined) weekly = fresh;
      } catch {
        // Keep previous cached weekly snapshot on transient probe failure.
      }
    }

    return commitRuntime({
      status,
      probedAt,
      ...(verifiedOk ? { lastVerifiedOkAt: probedAt } : status === "ok" && prev?.lastVerifiedOkAt ? { lastVerifiedOkAt: prev.lastVerifiedOkAt } : {}),
      ...(weekly && weekly.length > 0 ? { weekly } : {}),
    });
  }

  private async checkCodexAuth(resolved: ResolvedAccount, executable: string | null): Promise<CliAccountStatus> {
    const authFile = this.pathApi.join(resolved.effectiveDir, "auth.json");
    try {
      const text = await readFile(authFile, "utf8");
      const data = JSON.parse(text) as Record<string, unknown>;
      if (data && typeof data === "object" && (data.OPENAI_API_KEY || data.tokens || data.access_token)) {
        return "ok";
      }
    } catch {
      // Fall through to CLI check (supports OS keyring credential storage).
    }
    if (!executable) return resolved.row.builtIn ? "unknown" : "unauth";
    const env = this.buildIsolatedEnv(resolved);
    return new Promise<CliAccountStatus>((resolve) => {
      execCli(executable, ["login", "status"], { env, timeout: 10_000 }, (err, stdout, stderr) => {
        if (!err) { resolve("ok"); return; }
        const text = `${stdout ?? ""}\n${stderr ?? ""}`.toLowerCase();
        if (text.includes("not logged in") || text.includes("logged out") || text.includes("no credentials") || text.includes("unauthenticated")) {
          resolve("unauth");
        } else {
          resolve(resolved.row.builtIn ? "unknown" : "unauth");
        }
      });
    });
  }

  private async checkClaudeAuth(resolved: ResolvedAccount, executable: string | null): Promise<CliAccountStatus> {
    if (!executable) return resolved.row.builtIn ? "unknown" : "unauth";
    const env = this.buildIsolatedEnv(resolved);
    try {
      const stdout = await new Promise<string>((resolve, reject) => {
        execCli(executable, ["auth", "status", "--json"], { env, timeout: 12_000 }, (err, out) => {
          if (err) reject(err);
          else resolve(out);
        });
      });
      const parsed = JSON.parse(stdout) as { loggedIn?: unknown };
      return parsed.loggedIn === true ? "ok" : "unauth";
    } catch {
      const cred = this.pathApi.join(resolved.effectiveDir, ".credentials.json");
      return existsSync(cred) ? "ok" : (resolved.row.builtIn ? "unknown" : "unauth");
    }
  }

  private async checkAgyAuth(
    resolved: ResolvedAccount,
    executable: string | null,
    prev?: CachedRuntime,
  ): Promise<{ status: CliAccountStatus; verified: boolean }> {
    const candidates = [
      this.pathApi.join(resolved.effectiveDir, "oauth_creds.json"),
      this.pathApi.join(resolved.effectiveDir, "credentials.json"),
      ...(resolved.agyGeminiDir ? [this.pathApi.join(resolved.agyGeminiDir, "oauth_creds.json")] : []),
    ];
    for (const file of candidates) {
      if (existsSync(file)) return { status: "ok", verified: true };
    }
    const recentOk = resolved.row.builtIn
      && prev?.lastVerifiedOkAt !== undefined
      && Date.now() - prev.lastVerifiedOkAt < 10 * 60_000;
    if (!executable) return recentOk ? { status: "ok", verified: false } : { status: "unknown", verified: false };
    const env = this.buildIsolatedEnv(resolved);
    env.AGY_CLI_DISABLE_AUTO_UPDATE = "true";
    const args = ["usage", "--json", ...this.extraLaunchArgs(resolved)];
    return new Promise<{ status: CliAccountStatus; verified: boolean }>((resolve) => {
      execCli(executable, args, { env, timeout: 10_000, maxBuffer: 512 * 1024 }, (err, stdout, stderr) => {
        if (!err && stdout) {
          try {
            const parsed = JSON.parse(stdout) as Record<string, unknown> | null;
            if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
              if (parsed.loggedIn === false || parsed.authenticated === false) {
                resolve({ status: "unauth", verified: false });
                return;
              }
              if (
                !parsed.error
                && (Array.isArray(parsed.windows)
                  || Array.isArray(parsed.quotas)
                  || Array.isArray(parsed.buckets)
                  || parsed.loggedIn === true
                  || parsed.authenticated === true)
              ) {
                resolve({ status: "ok", verified: true });
                return;
              }
            }
          } catch {
            // Fall through to error text inspection.
          }
        }
        const text = `${stdout ?? ""}\n${stderr ?? ""}`.toLowerCase();
        if (text.includes("not logged in") || text.includes("logged out") || text.includes("no credentials")
          || text.includes("unauthenticated") || text.includes("unauthorized") || text.includes("login required")
          || text.includes("please sign in")) {
          resolve({ status: "unauth", verified: false });
        } else {
          resolve(recentOk ? { status: "ok", verified: false } : { status: resolved.row.builtIn ? "unknown" : "unauth", verified: false });
        }
      });
    });
  }
}
