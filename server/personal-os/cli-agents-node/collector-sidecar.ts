// Embedded TokenDance collector sidecar manager for nex_bot desktop DeviceNode.
//
// Coexistence contract with standalone TokenDance Desktop:
// - Shares TokenDance's exact data directory (`AppPaths::production()`), reading
//   `installation-id` (`ins_xxx`) and `collector-owner.json`.
// - When standalone TokenDance Desktop is installed and running (`owner === "tokendance"`),
//   this manager never spawns a competing collector and yields cleanly.
// - When running standalone (`--owner=nexbot`) and TokenDance Desktop starts later,
//   the sidecar flushes and exits with code 75; this manager detects exit 75 and
//   parks calmly instead of crash-looping.

import { spawn, type ChildProcess } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, unlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import type { CollectorBootstrapPayload, CollectorOwnerMode } from "../../../shared/cli-stats.ts";

export const COLLECTOR_YIELD_EXIT_CODE = 75;

const RECHECK_YIELD_MS = 60_000;
const BASE_BACKOFF_MS = 10_000;
const MAX_BACKOFF_MS = 60_000;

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

async function isPrimaryTokenDanceAlive(collectorDir: string): Promise<boolean> {
  const record = readOwnerRecord(collectorDir);
  if (!record || record.owner !== "tokendance" || !record.controlPort) return false;
  try {
    const response = await fetch(`http://127.0.0.1:${record.controlPort}/status`, {
      signal: AbortSignal.timeout(800),
    });
    if (!response.ok) return false;
    const body = (await response.json()) as { owner?: string };
    return body.owner === "tokendance";
  } catch {
    return false;
  }
}

export function resolveCollectorBinary(explicit?: string, env: NodeJS.ProcessEnv = process.env): string | undefined {
  const candidates = [
    explicit,
    env.NEX_TOKENDANCE_COLLECTOR_BIN,
    env.TOKENDANCE_COLLECTOR_BIN,
  ].filter((p): p is string => Boolean(p && p.trim()));

  const exeName = process.platform === "win32" ? "tokendance-collector.exe" : "tokendance-collector";
  const resourcesPath = (process as NodeJS.Process & { resourcesPath?: string }).resourcesPath;
  if (resourcesPath) {
    candidates.push(path.join(resourcesPath, "bin", exeName));
    candidates.push(path.join(resourcesPath, exeName));
  }

  for (const candidate of candidates) {
    if (existsSync(candidate)) return candidate;
  }
  return undefined;
}

export class CollectorSidecarManager {
  private readonly collectorDir: string;
  private readonly binaryPath?: string;
  private child?: ChildProcess;
  private timer?: NodeJS.Timeout;
  private stopping = false;
  private backoffMs = BASE_BACKOFF_MS;
  private pendingBootstrapFile?: string;
  private apiBaseUrl?: string;
  private ownerState: CollectorOwnerMode = "none";

  constructor(private readonly options: CollectorSidecarOptions = {}) {
    this.collectorDir = options.collectorDir ?? resolveTokenDanceCollectorDir();
    this.binaryPath = resolveCollectorBinary(options.binaryPath);
    this.refreshOwnerSnapshot();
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

  /** Whether an embedded `tokendance-collector` binary is available and not yielded to Desktop. */
  needsBootstrap(): boolean {
    if (!this.binaryPath) return false;
    if (this.owner() === "tokendance") return false;
    const sessionFile = path.join(this.collectorDir, "sidecar-session.json");
    return !existsSync(sessionFile);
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

  /** Persist a one-time bootstrap payload to a 0600 file and launch/notify the sidecar. */
  async applyBootstrap(payload: CollectorBootstrapPayload): Promise<void> {
    if (this.stopping) return;
    if (await isPrimaryTokenDanceAlive(this.collectorDir)) {
      this.ownerState = "tokendance";
      this.options.onChange?.();
      return;
    }
    mkdirSync(this.collectorDir, { recursive: true, mode: 0o700 });
    const bootstrapPath = path.join(this.collectorDir, "nexbot-bootstrap.json");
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
    this.pendingBootstrapFile = bootstrapPath;
    this.apiBaseUrl = payload.apiBaseUrl;
    await this.ensureRunning();
  }

  async ensureRunning(): Promise<void> {
    if (this.stopping || !this.binaryPath) return;
    if (this.child && this.child.exitCode === null && !this.child.killed) return;

    if (await isPrimaryTokenDanceAlive(this.collectorDir)) {
      this.ownerState = "tokendance";
      this.options.onChange?.();
      this.scheduleCheck(RECHECK_YIELD_MS);
      return;
    }

    clearTimeout(this.timer);
    const args = ["--owner=nexbot"];
    if (this.apiBaseUrl) args.push(`--api-base=${this.apiBaseUrl}`);
    if (this.pendingBootstrapFile) args.push(`--bootstrap-file=${this.pendingBootstrapFile}`);
    if (this.options.collectorDir) args.push(`--data-root=${this.options.collectorDir}`);

    const child = spawn(this.binaryPath, args, {
      windowsHide: true,
      stdio: "ignore",
    });
    this.child = child;
    this.ownerState = "nexbot";
    this.options.onChange?.();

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
    if (this.pendingBootstrapFile && existsSync(this.pendingBootstrapFile)) {
      try {
        unlinkSync(this.pendingBootstrapFile);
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
