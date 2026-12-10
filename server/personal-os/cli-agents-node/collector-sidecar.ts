// Embedded TokenDance collector sidecar manager for nex_bot desktop DeviceNode
// (Windows & macOS desktop clients only — mobile clients never bundle it).
//
// Coexistence contract with standalone TokenDance Desktop:
// - Shares TokenDance's exact data directory (`AppPaths::production()`), reading
//   `installation-id` (`ins_xxx`) and `collector-owner.json`.
// - NexBot has higher priority than standalone TokenDance Desktop: when NexBot is
//   installed and running, this manager always launches `tokendance-collector --owner=nexbot`,
//   which requests any running standalone TokenDance Desktop to yield cleanly via
//   `/control/yield` before acquiring `collector.lock`.
// - If an older standalone TokenDance Desktop without `/control/yield` still holds
//   `collector.lock`, the sidecar exits and retries with backoff until it can take over.

import { spawn, type ChildProcess } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, statSync, unlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import type { CollectorBootstrapPayload, CollectorOwnerMode } from "../../../shared/cli-stats.ts";

export const COLLECTOR_YIELD_EXIT_CODE = 75;

const RECHECK_YIELD_MS = 60_000;
const BASE_BACKOFF_MS = 10_000;
const MAX_BACKOFF_MS = 60_000;
/** Refresh the sidecar's session bearer on reconnect if older than 6 hours. */
const SESSION_REFRESH_AGE_MS = 6 * 60 * 60 * 1000;

interface OwnerRecordFile {
  owner?: string;
  pid?: number;
  controlPort?: number;
  installationId?: string;
}

export interface CollectorSidecarOptions {
  /** Override collector binary path (defaults to env or bundled resource path). */
  binaryPath?: string;
  /** Override shared TokenDance collector directory (tests only). */
  collectorDir?: string;
  /** Override platform/arch lookup (tests only). */
  platform?: NodeJS.Platform;
  arch?: string;
  /** Called whenever installationId or collectorOwner changes so DeviceNode can refresh hello/state. */
  onChange?: () => void;
}

/** Matches TokenDance Rust `AppPaths::production().collector` on all three desktop OSes. */
export function resolveTokenDanceCollectorDir(env: NodeJS.ProcessEnv = process.env): string {
  if (env.TOKENDANCE_DATA_ROOT?.trim()) {
    return path.resolve(env.TOKENDANCE_DATA_ROOT.trim());
  }
  if (process.platform === "win32") {
    const localAppData = env.LOCALAPPDATA?.trim() || path.join(os.homedir(), "AppData", "Local");
    return path.join(localAppData, "TokenDance", "collector");
  }
  if (process.platform === "darwin") {
    return path.join(os.homedir(), "Library", "Application Support", "io.tokendance.desktop", "collector");
  }
  const xdg = env.XDG_DATA_HOME?.trim() || path.join(os.homedir(), ".local", "share");
  return path.join(xdg, "TokenDance", "collector");
}

/** Reads the shared TokenDance `installation-id` (`ins_xxx`) if already generated on this device. */
export function readTokenDanceInstallationId(collectorDir = resolveTokenDanceCollectorDir()): string | undefined {
  const file = path.join(collectorDir, "installation-id");
  if (!existsSync(file)) return undefined;
  try {
    const value = readFileSync(file, "utf8").trim();
    return /^ins_[A-Za-z0-9_-]{8,128}$/.test(value) ? value : undefined;
  } catch {
    return undefined;
  }
}

function readOwnerRecord(collectorDir: string): OwnerRecordFile | null {
  const file = path.join(collectorDir, "collector-owner.json");
  if (!existsSync(file)) return null;
  try {
    return JSON.parse(readFileSync(file, "utf8")) as OwnerRecordFile;
  } catch {
    return null;
  }
}

export interface ResolveCollectorBinaryOptions {
  explicit?: string;
  env?: NodeJS.ProcessEnv;
  platform?: NodeJS.Platform;
  arch?: string;
  moduleUrl?: string;
}

/**
 * Locate the bundled `tokendance-collector` binary (Windows and macOS clients, and the Linux node).
 * Mirrors `locateHerdrCore` (`hc.ts`):
 *  1. Explicit override / env (`NEX_TOKENDANCE_COLLECTOR_BIN`, `TOKENDANCE_COLLECTOR_BIN`)
 *  2. Packaged `../tokendance-collector/<exe>` relative to `client-node/client-node.js`
 *     (works identically in Windows Electron `Resources/client-executor/` and macOS
 *     `NexBot.app/Contents/Resources/Executor/client-executor/`)
 *  3. Dev staging `dist-native/tokendance-collector/<platform>-<arch>/<exe>`
 *  4. Electron `process.resourcesPath` fallbacks
 */
export function resolveCollectorBinary(
  explicitOrOptions?: string | ResolveCollectorBinaryOptions,
  envArg: NodeJS.ProcessEnv = process.env,
): string | undefined {
  const opts: ResolveCollectorBinaryOptions =
    typeof explicitOrOptions === "string" || explicitOrOptions === undefined
      ? { explicit: explicitOrOptions, env: envArg }
      : explicitOrOptions;
  const env = opts.env ?? process.env;
  const platform = opts.platform ?? process.platform;
  const arch = opts.arch ?? process.arch;

  const overrides = [
    opts.explicit,
    env.NEX_TOKENDANCE_COLLECTOR_BIN,
    env.TOKENDANCE_COLLECTOR_BIN,
  ].filter((p): p is string => Boolean(p && p.trim()));
  for (const candidate of overrides) {
    if (existsSync(candidate)) return path.resolve(candidate);
  }

  // The desktop clients and the Linux node bundle the collector sidecar.
  if (platform !== "win32" && platform !== "darwin" && platform !== "linux") return undefined;

  const exeName = platform === "win32" ? "tokendance-collector.exe" : "tokendance-collector";
  const here = path.dirname(fileURLToPath(opts.moduleUrl ?? import.meta.url));
  const candidates: string[] = [
    path.resolve(here, "..", "tokendance-collector", exeName),
  ];

  // Dev checkout lookup (walk up from source/built bundle to repo root).
  let directory = here;
  for (let depth = 0; depth < 8; depth += 1) {
    candidates.push(path.join(directory, "dist-native", "tokendance-collector", `${platform}-${arch}`, exeName));
    const parent = path.dirname(directory);
    if (parent === directory) break;
    directory = parent;
  }

  const resourcesPath = (process as NodeJS.Process & { resourcesPath?: string }).resourcesPath;
  if (resourcesPath) {
    candidates.push(path.join(resourcesPath, "client-executor", "tokendance-collector", exeName));
    candidates.push(path.join(resourcesPath, "bin", exeName));
    candidates.push(path.join(resourcesPath, exeName));
  }

  for (const candidate of candidates) {
    if (existsSync(candidate)) return path.resolve(candidate);
  }
  return undefined;
}

export class CollectorSidecarManager {
  private readonly collectorDir: string;
  private readonly binaryPath?: string;
  private child?: ChildProcess;
  private timer?: NodeJS.Timeout;
  private identityTimers: NodeJS.Timeout[] = [];
  private stopping = false;
  private backoffMs = BASE_BACKOFF_MS;
  private apiBaseUrl?: string;
  private ownerState: CollectorOwnerMode = "none";
  private lastBootstrappedOwner?: string;

  constructor(private readonly options: CollectorSidecarOptions = {}) {
    this.collectorDir = options.collectorDir ?? resolveTokenDanceCollectorDir();
    this.binaryPath = resolveCollectorBinary({
      explicit: options.binaryPath,
      platform: options.platform,
      arch: options.arch,
    });
    this.refreshOwnerSnapshot();
  }

  /** True when a bundled `tokendance-collector` binary is present on this desktop client. */
  available(): boolean {
    return Boolean(this.binaryPath);
  }

  /** Returns the current shared installation ID (`ins_xxx`) if present on disk. */
  installationId(): string | undefined {
    return readTokenDanceInstallationId(this.collectorDir);
  }

  /** Reports who currently owns telemetry collection on this machine. */
  owner(): CollectorOwnerMode {
    this.refreshOwnerSnapshot();
    return this.ownerState;
  }

  /** Matches TokenDance Rust `AppPaths::sidecar_session_path()` (`collector-session.json`). */
  private sessionFilePath(): string {
    return path.join(this.collectorDir, "collector-session.json");
  }

  private bootstrapFilePath(): string {
    return path.join(this.collectorDir, "nexbot-bootstrap.json");
  }

  hasSavedSession(): boolean {
    return existsSync(this.sessionFilePath());
  }

  private readSavedSessionApiBase(): string | undefined {
    const file = this.sessionFilePath();
    if (!existsSync(file)) return undefined;
    try {
      const saved = JSON.parse(readFileSync(file, "utf8")) as { apiBaseUrl?: unknown };
      return typeof saved.apiBaseUrl === "string" && saved.apiBaseUrl.trim()
        ? saved.apiBaseUrl.trim()
        : undefined;
    } catch {
      return undefined;
    }
  }

  /**
   * Whether an embedded `tokendance-collector` binary is available and needs fresh
   * credentials (no saved session, unregistered installation, owner changed, or session older than 6h).
   * NexBot takes priority over standalone TokenDance Desktop, so an existing `tokendance`
   * owner never blocks bootstrap.
   */
  needsBootstrap(ownerId?: string): boolean {
    if (!this.binaryPath) return false;
    const sessionFile = this.sessionFilePath();
    if (!existsSync(sessionFile)) return true;
    if (ownerId && this.lastBootstrappedOwner && this.lastBootstrappedOwner !== ownerId) return true;
    try {
      const mtimeMs = statSync(sessionFile).mtimeMs;
      if (Date.now() - mtimeMs >= SESSION_REFRESH_AGE_MS) return true;
      const saved = JSON.parse(readFileSync(sessionFile, "utf8")) as {
        registeredInstallationId?: unknown;
      };
      if (typeof saved.registeredInstallationId !== "string" || !saved.registeredInstallationId.trim()) {
        return true;
      }
    } catch {
      return true;
    }
    return false;
  }

  private refreshOwnerSnapshot() {
    if (this.child && this.child.exitCode === null && !this.child.killed) {
      this.ownerState = "nexbot";
      return;
    }
    const record = readOwnerRecord(this.collectorDir);
    if (record?.owner === "tokendance") {
      this.ownerState = "tokendance";
    } else if (record?.owner === "nexbot") {
      this.ownerState = "nexbot";
    } else {
      this.ownerState = "none";
    }
  }

  private scheduleIdentityRefresh() {
    for (const t of this.identityTimers) clearTimeout(t);
    this.identityTimers = [];
    // On a fresh machine or first registration, the sidecar writes `installation-id`
    // within ~1s (initial) and updates it to the server-assigned ID on the first 5s tick.
    // Re-notify DeviceNode so Core immediately links deviceId <-> installationId.
    for (const delayMs of [1500, 6500, 15_000]) {
      const t = setTimeout(() => {
        if (this.stopping) return;
        this.refreshOwnerSnapshot();
        this.options.onChange?.();
      }, delayMs);
      t.unref();
      this.identityTimers.push(t);
    }
  }

  /** Persist a one-time bootstrap payload to a 0600 file and launch/notify the sidecar. */
  async applyBootstrap(payload: CollectorBootstrapPayload, ownerId?: string): Promise<void> {
    if (this.stopping || !this.binaryPath) return;
    mkdirSync(this.collectorDir, { recursive: true, mode: 0o700 });
    const bootstrapPath = this.bootstrapFilePath();
    writeFileSync(
      bootstrapPath,
      JSON.stringify({
        apiBaseUrl: payload.apiBaseUrl,
        sessionBearer: payload.sessionBearer,
        deviceGrantToken: payload.deviceGrantToken,
        bindingStatusVersion: payload.bindingStatusVersion,
      }),
      { mode: 0o600 },
    );
    this.apiBaseUrl = payload.apiBaseUrl;
    if (ownerId) this.lastBootstrappedOwner = ownerId;
    await this.ensureRunning();
  }

  async ensureRunning(): Promise<void> {
    if (this.stopping || !this.binaryPath) return;
    if (this.child && this.child.exitCode === null && !this.child.killed) {
      this.scheduleIdentityRefresh();
      return;
    }

    // Do not spawn without either a saved session or a pending bootstrap file.
    const bootstrapPath = this.bootstrapFilePath();
    if (!this.hasSavedSession() && !existsSync(bootstrapPath)) return;

    clearTimeout(this.timer);
    // Always pass `--bootstrap-file` so credential refreshes written later are picked up on the next 5s tick.
    const args = ["--owner=nexbot", `--bootstrap-file=${bootstrapPath}`];
    const effectiveApiBase = this.apiBaseUrl ?? this.readSavedSessionApiBase();
    if (effectiveApiBase) args.push(`--api-base=${effectiveApiBase}`);
    if (this.options.collectorDir) args.push(`--data-root=${this.options.collectorDir}`);

    const childEnv = { ...process.env };
    delete childEnv.TOKENDANCE_API_BASE_URL;
    delete childEnv.TOKENSHOW_API_BASE_URL;

    const child = spawn(this.binaryPath, args, {
      windowsHide: true,
      stdio: "ignore",
      env: childEnv,
    });
    this.child = child;
    this.ownerState = "nexbot";
    this.options.onChange?.();
    this.scheduleIdentityRefresh();

    child.once("error", () => {
      if (this.child === child) this.child = undefined;
      this.refreshOwnerSnapshot();
      this.options.onChange?.();
      this.scheduleCheck(this.nextBackoff());
    });

    child.once("exit", (code) => {
      if (this.child === child) this.child = undefined;
      if (this.stopping) return;
      if (code === COLLECTOR_YIELD_EXIT_CODE) {
        this.backoffMs = BASE_BACKOFF_MS;
        this.ownerState = "tokendance";
        this.options.onChange?.();
        this.scheduleCheck(RECHECK_YIELD_MS);
        return;
      }
      this.refreshOwnerSnapshot();
      this.options.onChange?.();
      this.scheduleCheck(this.nextBackoff());
    });
  }

  private nextBackoff(): number {
    const delay = this.backoffMs;
    this.backoffMs = Math.min(MAX_BACKOFF_MS, this.backoffMs * 2);
    return delay;
  }

  private scheduleCheck(delayMs: number) {
    if (this.stopping) return;
    clearTimeout(this.timer);
    this.timer = setTimeout(() => {
      void this.ensureRunning();
    }, delayMs);
    this.timer.unref();
  }

  async stop(): Promise<void> {
    this.stopping = true;
    clearTimeout(this.timer);
    for (const t of this.identityTimers) clearTimeout(t);
    this.identityTimers = [];
    const bootstrapPath = this.bootstrapFilePath();
    if (existsSync(bootstrapPath)) {
      try {
        unlinkSync(bootstrapPath);
      } catch {
        // Ignore cleanup failure.
      }
    }
    const child = this.child;
    this.child = undefined;
    if (child && child.exitCode === null && !child.killed) {
      child.kill();
    }
    this.ownerState = "none";
  }
}
