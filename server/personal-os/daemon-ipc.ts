// Four-tier OS-authenticated private IPC for NexBot Desktop Daemon (v4 plan §3.7, closing P1-01 / R11).
//
// Privilege tiers:
// 1. `public_state`:       `ping`, `get_state`, `subscribe_public`
// 2. `gui_trusted`:        `subscribe`, `get_session_snapshot`, `set_session`, `logout`, `stop_all`,
//                          `resume_active`, `set_cli_agents`, `set_computer`, `reconcile`,
//                          `sync_protected_identities`, `check_session_auth`
// 3. `update_coordinator`: `handoff_status`, `enter_draining`, `cancel_draining`, `prepare_handoff`
//                          (also permitted for `gui_trusted`)
// 4. `uninstall_stop`:     `uninstall_stop` (strictly scoped to stopping this installation's daemon;
//                          CANNOT read credentials, mutate sessions, or resume).
//
// Bidirectional OS-level peer verification:
// - macOS: `0700` dir + `0600` Unix domain socket, UTF-8 byte length <= 100 bytes checked on BOTH
//   primary and `<tmpdir>` fallback paths, rejecting traversal/symlinks; server inspects peer via
//   `LOCAL_PEERPID` + `getpeereid` (UID) + `SecCodeCopyGuestWithAttributes` + `proc_pidpath`.
// - Windows: Named Pipe with current-user SID DACL + `PIPE_REJECT_REMOTE_CLIENTS` via compiled
//   `nexbot-win-ipc.exe`; server verifies `GetNamedPipeClientProcessId` + `TokenUser` SID + image
//   path (+ Authenticode in packaged mode); client verifies `GetNamedPipeServerProcessId` inversely.
// - Dev / isolated fixture mode: explicit same-user isolated whitelist (never weakens prod checks).
import { spawn, type ChildProcess } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, existsSync, lstatSync, mkdirSync, realpathSync, unlinkSync } from "node:fs";
import { createRequire } from "node:module";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { assertProfileRootSafe } from "./daemon-locks.ts";

export type IpcPrivilegeTier = "public_state" | "gui_trusted" | "update_coordinator" | "uninstall_stop";

export type DaemonIpcOp =
  | "narrow_role"
  | "ping"
  | "get_state"
  | "subscribe_public"
  | "subscribe"
  | "get_session_snapshot"
  | "set_session"
  | "logout"
  | "stop_all"
  | "resume_active"
  | "set_cli_agents"
  | "set_computer"
  | "reconcile"
  | "sync_protected_identities"
  | "check_session_auth"
  | "report_upgrade_status"
  | "handoff_status"
  | "enter_draining"
  | "cancel_draining"
  | "prepare_handoff"
  | "uninstall_stop";

/** Authoritative mapping from each IPC operation to the privilege tier(s) allowed to invoke it (R11). */
export const IPC_OP_ALLOWED_TIERS: Readonly<Record<DaemonIpcOp, readonly IpcPrivilegeTier[]>> = Object.freeze({
  narrow_role: ["public_state", "gui_trusted", "update_coordinator", "uninstall_stop"],
  ping: ["public_state", "gui_trusted", "update_coordinator", "uninstall_stop"],
  get_state: ["public_state", "gui_trusted", "update_coordinator", "uninstall_stop"],
  subscribe_public: ["public_state", "gui_trusted", "update_coordinator", "uninstall_stop"],
  subscribe: ["gui_trusted"],
  get_session_snapshot: ["gui_trusted"],
  set_session: ["gui_trusted"],
  logout: ["gui_trusted"],
  stop_all: ["gui_trusted"],
  resume_active: ["gui_trusted"],
  set_cli_agents: ["gui_trusted"],
  set_computer: ["gui_trusted"],
  reconcile: ["gui_trusted"],
  sync_protected_identities: ["gui_trusted"],
  check_session_auth: ["gui_trusted"],
  report_upgrade_status: ["gui_trusted"],
  handoff_status: ["update_coordinator", "gui_trusted"],
  enter_draining: ["update_coordinator", "gui_trusted"],
  cancel_draining: ["update_coordinator", "gui_trusted"],
  prepare_handoff: ["update_coordinator", "gui_trusted"],
  uninstall_stop: ["uninstall_stop", "gui_trusted"],
});

export interface PeerIdentity {
  pid: number;
  uid?: number;
  sid?: string;
  executablePath?: string | null;
  bundleId?: string | null;
  teamId?: string | null;
  signed?: boolean;
  authenticodeVerified?: boolean;
  signerThumbprint?: string | null;
  /** Explicit declared role hint (NEVER trusted alone; only narrows or matches verified binary/signature). */
  claimedRole?: IpcPrivilegeTier;
}

export interface PeerAuthPolicy {
  platform: NodeJS.Platform;
  /** Expected current OS user UID (POSIX) or SID (Windows). Cross-user peers are ALWAYS rejected. */
  expectedUid?: number;
  expectedSid?: string;
  /** Packaged/signed mode requires OS code signature verification (Authenticode on Win / Team or BundleId on Mac). */
  requireCodeSignature?: boolean;
  /** Allowed macOS bundle IDs for trusted GUI (e.g. `cn.nexorai.nexbot`). */
  allowedMacBundleIds?: readonly string[];
  /** Expected Apple Team ID in Developer ID / signed builds (optional in ad-hoc preview builds). */
  expectedMacTeamId?: string | null;
  /** Allowed executable image paths (case-insensitive on win32/darwin) for trusted GUI processes. */
  allowedGuiExecutables?: readonly string[];
  /** Allowed executable image paths / prefixes for registered update coordinators. */
  allowedUpdaterExecutables?: readonly string[];
  /** An in-flight macOS swap may move the signed parent out of the installed bundle. */
  verifyMacHandoffProbe?: (peer: PeerIdentity) => boolean;
  /** Allowed executable image paths for NSIS / uninstall-stop callers. */
  allowedUninstallerExecutables?: readonly string[];
  /** Explicit isolated dev/fixture mode whitelist. */
  fixtureMode?: boolean;
  allowedFixturePids?: readonly number[];
  /** Optional policy flag: allow same-user unprivileged processes to read `public_state` only (default false). */
  allowSameUserPublicState?: boolean;
}

export interface PeerAuthDecision {
  allowed: boolean;
  tier: IpcPrivilegeTier | null;
  reason: string;
  probeOnly?: boolean;
}

export const MAX_UNIX_SOCKET_UTF8_BYTES = 100;
const MAX_IPC_LINE_BYTES = 2 * 1024 * 1024;

function normalizeExecPath(p: string | null | undefined, platform: NodeJS.Platform): string | null {
  if (typeof p !== "string" || !p.trim() || p.includes("\0")) return null;
  const resolved = path.resolve(p.trim());
  return platform === "win32" || platform === "darwin" ? resolved.toLowerCase() : resolved;
}

function pathMatchesList(actual: string | null, allowed: readonly string[] | undefined, platform: NodeJS.Platform): boolean {
  if (!actual || !allowed || allowed.length === 0) return false;
  return allowed.some((entry) => {
    const norm = normalizeExecPath(entry, platform);
    return norm !== null && norm === actual;
  });
}

/**
 * Four-tier OS peer authorization evaluator (R11).
 * Cross-user peers are unconditionally rejected. Signed/packaged builds enforce code signature
 * + bundle/image path matching; `uninstall_stop` is strictly confined and never escalates.
 */
export function authorizePeer(peer: PeerIdentity | null | undefined, policy: PeerAuthPolicy): PeerAuthDecision {
  if (!peer || !Number.isInteger(peer.pid) || peer.pid <= 1) {
    return { allowed: false, tier: null, reason: "missing_peer_pid" };
  }

  // 1. Mandatory OS user boundary check (prevents cross-user IPC access).
  if (policy.platform === "win32") {
    if (!policy.expectedSid || !peer.sid || peer.sid.toLowerCase() !== policy.expectedSid.toLowerCase()) {
      return { allowed: false, tier: null, reason: "user_sid_mismatch" };
    }
  } else {
    if (policy.expectedUid === undefined || peer.uid === undefined || peer.uid !== policy.expectedUid) {
      return { allowed: false, tier: null, reason: "user_uid_mismatch" };
    }
  }

  const execPath = normalizeExecPath(peer.executablePath, policy.platform);

  // 2. Explicit isolated dev/fixture mode whitelist (same user already verified above).
  if (policy.fixtureMode) {
    const pidAllowed = Boolean(policy.allowedFixturePids?.includes(peer.pid));
    const guiPathMatch = pathMatchesList(execPath, policy.allowedGuiExecutables, policy.platform);
    const updaterPathMatch = pathMatchesList(execPath, policy.allowedUpdaterExecutables, policy.platform);
    const uninstallPathMatch = pathMatchesList(execPath, policy.allowedUninstallerExecutables, policy.platform);
    if (peer.claimedRole === "uninstall_stop" && (pidAllowed || uninstallPathMatch || guiPathMatch)) {
      return { allowed: true, tier: "uninstall_stop", reason: "fixture_uninstall_stop" };
    }
    if (peer.claimedRole === "update_coordinator" && (pidAllowed || updaterPathMatch || guiPathMatch)) {
      return { allowed: true, tier: "update_coordinator", reason: "fixture_update_coordinator" };
    }
    if (peer.claimedRole === "public_state" && (pidAllowed || guiPathMatch || policy.allowSameUserPublicState)) {
      return { allowed: true, tier: "public_state", reason: "fixture_public_state" };
    }
    if (pidAllowed || guiPathMatch) {
      return { allowed: true, tier: "gui_trusted", reason: "fixture_gui_trusted" };
    }
    if (updaterPathMatch) {
      return { allowed: true, tier: "update_coordinator", reason: "fixture_updater_path" };
    }
    if (uninstallPathMatch) {
      return { allowed: true, tier: "uninstall_stop", reason: "fixture_uninstaller_path" };
    }
    return { allowed: false, tier: null, reason: "fixture_peer_not_whitelisted" };
  }

  // 3. Production signature verification when required.
  const signatureOk = (() => {
    if (!policy.requireCodeSignature) return true;
    if (policy.platform === "win32") {
      return peer.authenticodeVerified === true;
    }
    if (policy.platform === "darwin") {
      if (peer.signed !== true) return false;
      if (policy.expectedMacTeamId && peer.teamId !== policy.expectedMacTeamId) return false;
      return true;
    }
    return true;
  })();

  const macBundleMatch =
    policy.platform === "darwin" &&
    Boolean(peer.bundleId && policy.allowedMacBundleIds?.includes(peer.bundleId));
  const hasGuiPathAllowlist = Boolean(policy.allowedGuiExecutables && policy.allowedGuiExecutables.length > 0);
  const guiPathMatch = pathMatchesList(execPath, policy.allowedGuiExecutables, policy.platform);
  // On macOS production, bind BOTH release identity (bundleId + signature) AND exact installation path when provided (S2.28).
  const isMacTrustedGui =
    policy.platform === "darwin" &&
    macBundleMatch &&
    (!hasGuiPathAllowlist || guiPathMatch) &&
    signatureOk;
  const isGuiPath = policy.platform !== "darwin" && guiPathMatch && signatureOk;
  const isUpdaterPath = pathMatchesList(execPath, policy.allowedUpdaterExecutables, policy.platform) && signatureOk;
  const isUninstallPath = pathMatchesList(execPath, policy.allowedUninstallerExecutables, policy.platform) && signatureOk;

  // Explicit down-scoping: a trusted GUI binary invoked with `--uninstall-stop` claims `uninstall_stop` only.
  if (peer.claimedRole === "uninstall_stop") {
    if (isUninstallPath || isGuiPath || isMacTrustedGui) {
      return { allowed: true, tier: "uninstall_stop", reason: "verified_uninstall_stop" };
    }
    return { allowed: false, tier: null, reason: "unverified_uninstaller" };
  }

  if (peer.claimedRole === "update_coordinator") {
    if (isUpdaterPath || isGuiPath || isMacTrustedGui) {
      return { allowed: true, tier: "update_coordinator", reason: "verified_update_coordinator" };
    }
    return { allowed: false, tier: null, reason: "unverified_update_coordinator" };
  }

  if (isMacTrustedGui || isGuiPath) {
    return { allowed: true, tier: "gui_trusted", reason: "verified_gui_trusted" };
  }

  if (isUpdaterPath) {
    return { allowed: true, tier: "update_coordinator", reason: "verified_updater_executable" };
  }

  if (isUninstallPath) {
    return { allowed: true, tier: "uninstall_stop", reason: "verified_uninstaller_executable" };
  }

  // 0.2.99 sends only the installed path as its first --updater-exe. Never add
  // a temporary bundle to either permanent allowlist, even for a signed peer.
  if (
    macBundleMatch && policy.requireCodeSignature && policy.expectedMacTeamId && signatureOk &&
    !peer.claimedRole && policy.verifyMacHandoffProbe?.(peer)
  ) {
    return { allowed: true, tier: "update_coordinator", reason: "mac_handoff_probe", probeOnly: true };
  }

  if (policy.allowSameUserPublicState) {
    return { allowed: true, tier: "public_state", reason: "same_user_public_only" };
  }

  return { allowed: false, tier: null, reason: signatureOk ? "peer_identity_mismatch" : "peer_signature_unverified" };
}

export function isOpAllowedForTier(op: string, tier: IpcPrivilegeTier | null): op is DaemonIpcOp {
  if (!tier) return false;
  const allowed = IPC_OP_ALLOWED_TIERS[op as DaemonIpcOp];
  return Array.isArray(allowed) && allowed.includes(tier);
}

/** Downward-only role narrowing rules: a higher tier may drop privileges, NEVER escalate (R11). */
export function canNarrowTier(current: IpcPrivilegeTier, target: IpcPrivilegeTier): boolean {
  if (current === target) return true;
  if (target === "public_state") return true;
  if (current === "gui_trusted" && (target === "update_coordinator" || target === "uninstall_stop")) return true;
  return false;
}

/**
 * Validates and resolves a safe Unix domain socket path for macOS/POSIX (R11):
 * - Enforces UTF-8 byte length <= 100 bytes on BOTH primary AND `<tmpdir>` fallback paths.
 * - Rejects `..`, control characters, and any symlink along parent directories or the socket path.
 * - Ensures parent directory mode `0o700`.
 */
export function resolveSafeUnixSocketPath(options: {
  primaryDir: string;
  fallbackTmpDir?: string;
  profileId: string;
  profileRoot?: string;
  socketFileName?: string;
}): string {
  const hash = createHash("sha256").update(options.profileId).digest("hex").slice(0, 16);
  const fileName = options.socketFileName ?? "d.sock";
  if (!fileName || fileName.includes("/") || fileName.includes("\\") || fileName.includes("..") || /[\r\n\0]/.test(fileName)) {
    throw new Error("Invalid Unix socket filename");
  }

  // Validate profile root BEFORE any `mkdirSync` / `chmodSync` side effect on `primaryDir` (S2.32)!
  const resolvedPrimary = path.resolve(options.primaryDir);
  if (options.profileRoot) {
    assertProfileRootSafe(options.profileRoot);
  } else if (path.basename(resolvedPrimary) === "daemon") {
    assertProfileRootSafe(path.dirname(resolvedPrimary));
  }

  const validateDirNoSymlink = (rawDir: string): string => {
    if (!rawDir || /[\r\n\0]/.test(rawDir) || rawDir.split(/[\\/]/).includes("..")) {
      throw new Error(`Unsafe Unix socket directory: ${rawDir}`);
    }
    const abs = path.resolve(rawDir);
    if (existsSync(abs)) {
      const st = lstatSync(abs);
      if (st.isSymbolicLink() || !st.isDirectory()) {
        throw new Error(`Unix socket parent directory must not be a symlink: ${abs}`);
      }
      if (process.platform !== "win32" && typeof process.getuid === "function" && st.uid !== process.getuid()) {
        throw new Error(`Unix socket parent directory is owned by another user: ${abs}`);
      }
    }
    mkdirSync(abs, { recursive: true, mode: 0o700 });
    if (process.platform !== "win32") {
      chmodSync(abs, 0o700);
    }
    const real = realpathSync(abs);
    return real;
  };

  const checkCandidate = (dir: string, sockName: string): string | null => {
    const safeDir = validateDirNoSymlink(dir);
    const full = path.join(safeDir, sockName);
    if (existsSync(full)) {
      const st = lstatSync(full);
      if (st.isSymbolicLink() || (!st.isSocket() && process.platform !== "win32")) {
        throw new Error(`Refusing unsafe existing Unix socket path: ${full}`);
      }
    }
    const utf8Bytes = Buffer.byteLength(full, "utf8");
    if (utf8Bytes > MAX_UNIX_SOCKET_UTF8_BYTES) {
      return null;
    }
    return full;
  };

  const primary = checkCandidate(options.primaryDir, fileName);
  if (primary) return primary;

  const tmpBase = options.fallbackTmpDir ?? os.tmpdir();
  const fallbackDir = path.join(tmpBase, `nb-${hash.slice(0, 10)}`);
  const fallback = checkCandidate(fallbackDir, `${hash.slice(10, 16)}.sock`);
  if (!fallback) {
    throw new Error(
      `Both primary and fallback Unix socket paths exceed ${MAX_UNIX_SOCKET_UTF8_BYTES} UTF-8 bytes`,
    );
  }
  return fallback;
}

/** Validates an explicit Unix domain socket path passed via `--ipc-endpoint` (S2.30 / S2.32). */
export function validateExplicitUnixSocketPath(endpoint: string, options: { profileRoot?: string } = {}): string {
  if (!endpoint || /[\r\n\0]/.test(endpoint) || endpoint.split(/[\\/]/).includes("..")) {
    throw new Error(`Unsafe explicit Unix socket path: ${endpoint}`);
  }
  if (options.profileRoot) {
    assertProfileRootSafe(options.profileRoot);
  }
  const dir = path.dirname(path.resolve(endpoint));
  const base = path.basename(endpoint);
  if (!base || base === "." || base === "..") {
    throw new Error(`Invalid explicit Unix socket filename: ${endpoint}`);
  }
  if (path.basename(dir) === "daemon") {
    assertProfileRootSafe(path.dirname(dir));
  }
  if (existsSync(dir)) {
    const dst = lstatSync(dir);
    if (dst.isSymbolicLink() || !dst.isDirectory()) {
      throw new Error(`Explicit Unix socket parent must not be a symlink: ${dir}`);
    }
    if (process.platform !== "win32" && typeof process.getuid === "function" && dst.uid !== process.getuid()) {
      throw new Error(`Explicit Unix socket parent owned by another user: ${dir}`);
    }
  }
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  if (process.platform !== "win32") {
    chmodSync(dir, 0o700);
  }
  const canonical = path.join(realpathSync(dir), base);
  if (Buffer.byteLength(canonical, "utf8") > MAX_UNIX_SOCKET_UTF8_BYTES) {
    throw new Error(`Explicit Unix socket path exceeds ${MAX_UNIX_SOCKET_UTF8_BYTES} UTF-8 bytes`);
  }
  return canonical;
}

/** Deterministic Windows Named Pipe name scoped to user + profile + fixture isolation. */
export function resolveWindowsPipeName(options: {
  userIdentity: string;
  profileId: string;
  fixtureMode?: boolean;
}): string {
  const digest = createHash("sha256")
    .update(JSON.stringify(["nexbot-daemon-pipe-v1", options.userIdentity.toLowerCase(), options.profileId, Boolean(options.fixtureMode)]))
    .digest("hex")
    .slice(0, 24);
  return `\\\\.\\pipe\\nexbot-daemon-${options.fixtureMode ? "fix-" : ""}${digest}`;
}

/** Loads macOS native `inspectUnixPeer(fd)` from `mac-activity.node` when available. */
export type NativeUnixPeerInspector = (fd: number) => PeerIdentity | null;

let cachedMacPeerInspector: NativeUnixPeerInspector | null | undefined;
export function loadMacUnixPeerInspector(explicitAddonPath?: string): NativeUnixPeerInspector | null {
  if (!explicitAddonPath && cachedMacPeerInspector !== undefined) return cachedMacPeerInspector;
  if (process.platform !== "darwin") return null;
  const req = createRequire(import.meta.url);
  const hereDir = path.dirname(fileURLToPath(import.meta.url));
  const candidates = explicitAddonPath
    ? [explicitAddonPath]
    : [
        path.resolve(hereDir, "../mac-helper/mac-activity.node"),
        path.resolve(hereDir, "../../client-executor/mac-helper/mac-activity.node"),
      ];
  for (const candidate of candidates) {
    if (!existsSync(candidate)) continue;
    try {
      const mod = req(candidate) as { inspectUnixPeer?: (fd: number) => Record<string, unknown> | null };
      if (typeof mod.inspectUnixPeer === "function") {
        const inspect: NativeUnixPeerInspector = (fd: number) => {
          const info = mod.inspectUnixPeer?.(fd);
          if (!info || typeof info.pid !== "number") return null;
          return {
            pid: info.pid,
            uid: typeof info.uid === "number" ? info.uid : undefined,
            executablePath: typeof info.executablePath === "string" ? info.executablePath : null,
            bundleId: typeof info.bundleId === "string" ? info.bundleId : null,
            teamId: typeof info.teamId === "string" ? info.teamId : null,
            signed: info.signed === true,
          };
        };
        if (!explicitAddonPath) cachedMacPeerInspector = inspect;
        return inspect;
      }
    } catch {
      // Try next candidate
    }
  }
  if (!explicitAddonPath) cachedMacPeerInspector = null;
  return null;
}

export interface DaemonIpcRequest {
  id: number | string;
  op: DaemonIpcOp;
  params?: Record<string, unknown>;
}

export interface DaemonIpcResponse {
  id: number | string;
  ok: boolean;
  result?: unknown;
  error?: string;
  code?: string;
}

export interface DaemonIpcEvent {
  event: string;
  payload: unknown;
}

export interface AuthenticatedConnection {
  readonly id: number;
  readonly peer: PeerIdentity;
  readonly probeOnly?: boolean;
  tier: IpcPrivilegeTier;
  sendEvent(event: string, payload: unknown): void;
  close(): void;
}

export type IpcRequestHandler = (
  conn: AuthenticatedConnection,
  op: DaemonIpcOp,
  params: Record<string, unknown>,
) => Promise<unknown> | unknown;

export interface DaemonIpcServerOptions {
  /** Unix socket path (macOS/Linux) or Windows Named Pipe (`\\.\pipe\...`). */
  endpoint: string;
  policy: PeerAuthPolicy;
  onRequest: IpcRequestHandler;
  onDisconnect?: (conn: AuthenticatedConnection) => void;
  /** Custom peer inspector for Unix sockets (defaults to `mac-activity.node` on macOS). */
  inspectSocketPeer?: (socket: net.Socket) => Promise<PeerIdentity | null> | PeerIdentity | null;
  /** Path to compiled `nexbot-win-ipc.exe` for Windows DACL + `PIPE_REJECT_REMOTE_CLIENTS` + `GetNamedPipeClientProcessId`. */
  winIpcHelperPath?: string;
  /** Optional log callback (never logs tokens). */
  log?: (level: "debug" | "warn", message: string) => void;
}

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/**
 * Private OS-authenticated IPC server supporting:
 * - macOS/POSIX Unix domain sockets (`0o600`, peer verified via `LOCAL_PEERPID`/`getpeereid`/`SecCode`),
 * - Windows Named Pipe bridge via `nexbot-win-ipc.exe` (`current-user SID DACL`, `PIPE_REJECT_REMOTE_CLIENTS`,
 *   `GetNamedPipeClientProcessId`, `TokenUser` SID, `QueryFullProcessImageNameW`, `WinVerifyTrust`),
 * - Test/fixture socket injection via `inspectSocketPeer`.
 */
export class DaemonIpcServer {
  private server: net.Server | null = null;
  private winBridge: ChildProcess | null = null;
  private listeningEndpoint: string;
  private listeningSocketIdentity: { dev: number; ino: number } | null = null;
  private readonly connections = new Map<number, AuthenticatedConnection>();
  private nextConnId = 0;
  private closed = false;

  constructor(private readonly options: DaemonIpcServerOptions) {
    this.listeningEndpoint = options.endpoint;
  }

  get endpoint(): string {
    return this.listeningEndpoint;
  }

  get connectionCount(): number {
    return this.connections.size;
  }

  broadcast(event: string, payload: unknown, filter?: (conn: AuthenticatedConnection) => boolean): void {
    for (const conn of this.connections.values()) {
      if (filter && !filter(conn)) continue;
      conn.sendEvent(event, payload);
    }
  }

  async start(): Promise<void> {
    if (this.closed) throw new Error("IPC server is closed");
    if (this.options.policy.platform === "win32" && this.options.winIpcHelperPath && existsSync(this.options.winIpcHelperPath)) {
      await this.startWinBridge(this.options.winIpcHelperPath);
      return;
    }
    await this.startNetServer();
  }

  private async startWinBridge(helperPath: string): Promise<void> {
    const child = spawn(helperPath, ["--serve", "--pipe", this.options.endpoint], {
      stdio: ["pipe", "pipe", "pipe"],
      windowsHide: true,
    });
    this.winBridge = child;
    let buf = "";
    const winConns = new Map<number, AuthenticatedConnection>();

    const sendBridge = (msg: Record<string, unknown>) => {
      if (child.stdin && !child.stdin.destroyed) {
        try {
          child.stdin.write(`${JSON.stringify(msg)}\n`);
        } catch {
          // bridge exiting
        }
      }
    };

    await new Promise<void>((resolve, reject) => {
      let ready = false;
      const timer = setTimeout(() => {
        if (!ready) reject(new Error("Windows IPC helper timed out before ready"));
      }, 10_000);
      timer.unref?.();

      const onLine = (line: string) => {
        if (!line.trim()) return;
        let frame: Record<string, unknown>;
        try {
          const parsed = JSON.parse(line) as unknown;
          if (!isPlainRecord(parsed)) return;
          frame = parsed;
        } catch {
          return;
        }
        if (frame.type === "ready") {
          if (!ready) {
            ready = true;
            clearTimeout(timer);
            resolve();
          }
          return;
        }
        if (frame.type === "error" && !ready) {
          ready = true;
          clearTimeout(timer);
          reject(new Error(String(frame.error ?? "Windows IPC helper failed")));
          return;
        }
        const cid = typeof frame.connId === "number" ? frame.connId : -1;
        if (frame.type === "connect" && cid >= 0) {
          const rawPeer = isPlainRecord(frame.peer) ? frame.peer : {};
          const peer: PeerIdentity = {
            pid: typeof rawPeer.pid === "number" ? rawPeer.pid : 0,
            sid: typeof rawPeer.sid === "string" ? rawPeer.sid : undefined,
            executablePath: typeof rawPeer.executablePath === "string" ? rawPeer.executablePath : null,
            authenticodeVerified: rawPeer.authenticodeVerified === true,
            signerThumbprint: typeof rawPeer.signerThumbprint === "string" ? rawPeer.signerThumbprint : null,
          };
          const auth = authorizePeer(peer, this.options.policy);
          if (!auth.allowed || !auth.tier) {
            sendBridge({ type: "close", connId: cid });
            return;
          }
          const conn: AuthenticatedConnection = {
            id: cid,
            peer,
            tier: auth.tier,
            sendEvent: (event, payload) => sendBridge({ type: "send", connId: cid, line: JSON.stringify({ event, payload }) }),
            close: () => sendBridge({ type: "close", connId: cid }),
          };
          winConns.set(cid, conn);
          this.connections.set(cid, conn);
          return;
        }
        if (frame.type === "disconnect" && cid >= 0) {
          const conn = winConns.get(cid);
          winConns.delete(cid);
          this.connections.delete(cid);
          if (conn) this.options.onDisconnect?.(conn);
          return;
        }
        if (frame.type === "message" && cid >= 0 && typeof frame.line === "string") {
          const conn = winConns.get(cid);
          if (!conn) return;
          void this.handleLine(conn, frame.line, (reply) => {
            sendBridge({ type: "send", connId: cid, line: JSON.stringify(reply) });
          });
        }
      };

      child.stdout.setEncoding("utf8");
      child.stdout.on("data", (chunk: string) => {
        buf += chunk;
        let idx = buf.indexOf("\n");
        while (idx >= 0) {
          const line = buf.slice(0, idx).replace(/\r$/, "");
          buf = buf.slice(idx + 1);
          onLine(line);
          idx = buf.indexOf("\n");
        }
        if (buf.length > MAX_IPC_LINE_BYTES) buf = "";
      });
      child.once("error", (err) => {
        if (!ready) {
          ready = true;
          clearTimeout(timer);
          reject(err);
        }
      });
      child.once("exit", (code) => {
        if (!ready) {
          ready = true;
          clearTimeout(timer);
          reject(new Error(`Windows IPC helper exited early (${code ?? "null"})`));
        }
        for (const conn of winConns.values()) {
          this.connections.delete(conn.id);
          this.options.onDisconnect?.(conn);
        }
        winConns.clear();
      });
    });
  }

  private async startNetServer(): Promise<void> {
    if (this.options.policy.platform !== "win32" && !this.options.endpoint.startsWith("\\\\.\\pipe\\")) {
      this.listeningEndpoint = validateExplicitUnixSocketPath(this.options.endpoint);
      // Only remove a pre-existing endpoint when verified to be a dead Unix socket owned by this user with unchanged (dev, ino) (S2.30).
      if (existsSync(this.listeningEndpoint)) {
        const st = lstatSync(this.listeningEndpoint);
        if (st.isSymbolicLink() || !st.isSocket()) {
          throw new Error(`Refusing non-socket or symlinked IPC path: ${this.listeningEndpoint}`);
        }
        if (typeof process.getuid === "function" && st.uid !== process.getuid()) {
          throw new Error(`Refusing IPC socket owned by another user: ${this.listeningEndpoint}`);
        }
        const probeResult = await new Promise<{ status: "alive" | "stale" | "error"; code?: string }>((resolve) => {
          const probe = net.connect(this.listeningEndpoint);
          const timer = setTimeout(() => {
            probe.destroy();
            resolve({ status: "error", code: "ETIMEDOUT" });
          }, 1_000);
          timer.unref?.();
          probe.once("connect", () => {
            clearTimeout(timer);
            probe.destroy();
            resolve({ status: "alive" });
          });
          probe.once("error", (err: NodeJS.ErrnoException) => {
            clearTimeout(timer);
            if (err.code === "ECONNREFUSED" || err.code === "ENOENT") {
              resolve({ status: "stale", code: err.code });
            } else {
              resolve({ status: "error", code: err.code ?? "UNKNOWN" });
            }
          });
        });
        if (probeResult.status === "alive") {
          throw new Error(`Another Daemon IPC server is already listening on ${this.listeningEndpoint}`);
        }
        if (probeResult.status === "error") {
          throw new Error(`Unable to verify stale IPC socket (${probeResult.code ?? "error"}): ${this.listeningEndpoint}`);
        }
        // Re-verify (dev, ino) right before unlink so we NEVER delete a newly replaced socket (S2.30).
        try {
          const beforeUnlink = lstatSync(this.listeningEndpoint);
          if (beforeUnlink.isSocket() && beforeUnlink.dev === st.dev && beforeUnlink.ino === st.ino) {
            unlinkSync(this.listeningEndpoint);
          } else {
            throw new Error(`IPC socket changed identity during stale probe: ${this.listeningEndpoint}`);
          }
        } catch (err) {
          if ((err as NodeJS.ErrnoException)?.code !== "ENOENT") throw err;
        }
      }
    }

    const server = net.createServer((socket) => {
      void this.onNetConnection(socket);
    });
    await new Promise<void>((resolve, reject) => {
      server.once("error", reject);
      server.listen(this.listeningEndpoint, () => {
        server.off("error", reject);
        resolve();
      });
    });
    if (this.options.policy.platform !== "win32" && !this.listeningEndpoint.startsWith("\\\\.\\pipe\\")) {
      try {
        chmodSync(this.listeningEndpoint, 0o600);
        const st = lstatSync(this.listeningEndpoint);
        if (st.isSocket()) this.listeningSocketIdentity = { dev: st.dev, ino: st.ino };
      } catch (err) {
        await new Promise<void>((resolve) => server.close(() => resolve()));
        throw err;
      }
    }
    server.on("error", (err) => this.options.log?.("warn", `ipc server error: ${String(err)}`));
    this.server = server;
  }

  private async inspectNetPeer(socket: net.Socket): Promise<PeerIdentity | null> {
    if (this.options.inspectSocketPeer) {
      return await this.options.inspectSocketPeer(socket);
    }
    if (this.options.policy.platform === "darwin") {
      const inspector = loadMacUnixPeerInspector();
      const fd = (socket as unknown as { _handle?: { fd?: number } })._handle?.fd;
      if (inspector && typeof fd === "number" && fd >= 0) {
        return inspector(fd);
      }
    }
    return null;
  }

  private async onNetConnection(socket: net.Socket): Promise<void> {
    socket.setEncoding("utf8");
    socket.on("error", () => { /* handled by close */ });
    // Pause data until OS peer identity is verified; never read untrusted payloads before auth!
    socket.pause();
    let peer: PeerIdentity | null = null;
    try {
      peer = await this.inspectNetPeer(socket);
    } catch {
      peer = null;
    }
    const auth = authorizePeer(peer, this.options.policy);
    if (!auth.allowed || !auth.tier || !peer) {
      this.options.log?.("warn", `ipc rejected peer (${auth.reason})`);
      socket.destroy();
      return;
    }
    const connId = ++this.nextConnId;
    const writeLine = (obj: unknown) => {
      if (!socket.destroyed && socket.writable) {
        try { socket.write(`${JSON.stringify(obj)}\n`); } catch { /* ignore */ }
      }
    };
    const conn: AuthenticatedConnection = {
      id: connId,
      peer,
      tier: auth.tier,
      probeOnly: auth.probeOnly,
      sendEvent: (event, payload) => writeLine({ event, payload }),
      close: () => { if (!socket.destroyed) socket.destroy(); },
    };
    this.connections.set(connId, conn);

    let buffer = "";
    socket.on("data", (chunk: string) => {
      buffer += chunk;
      if (buffer.length > MAX_IPC_LINE_BYTES) {
        socket.destroy();
        return;
      }
      let idx = buffer.indexOf("\n");
      while (idx >= 0) {
        const line = buffer.slice(0, idx).replace(/\r$/, "");
        buffer = buffer.slice(idx + 1);
        void this.handleLine(conn, line, writeLine);
        idx = buffer.indexOf("\n");
      }
    });
    socket.once("close", () => {
      this.connections.delete(connId);
      this.options.onDisconnect?.(conn);
    });
    socket.resume();
  }

  private async handleLine(
    conn: AuthenticatedConnection,
    line: string,
    sendReply: (reply: DaemonIpcResponse) => void,
  ): Promise<void> {
    if (!line.trim()) return;
    let parsed: unknown;
    try {
      parsed = JSON.parse(line);
    } catch {
      return;
    }
    if (!isPlainRecord(parsed)) return;
    const id = typeof parsed.id === "number" || typeof parsed.id === "string" ? parsed.id : 0;
    const op = typeof parsed.op === "string" ? parsed.op : "";
    const params = isPlainRecord(parsed.params) ? parsed.params : {};

    // Explicit downward-only role narrowing (NEVER allows privilege escalation, R11).
    if (op === "narrow_role") {
      const target = typeof params.role === "string" ? (params.role as IpcPrivilegeTier) : null;
      if (
        !target ||
        !["public_state", "gui_trusted", "update_coordinator", "uninstall_stop"].includes(target) ||
        !canNarrowTier(conn.tier, target)
      ) {
        sendReply({
          id,
          ok: false,
          code: "forbidden",
          error: `Cannot narrow IPC tier from '${conn.tier}' to '${String(params.role)}'`,
        });
        return;
      }
      conn.tier = target;
      sendReply({ id, ok: true, result: { tier: conn.tier } });
      return;
    }

    if (
      !isOpAllowedForTier(op, conn.tier) ||
      (conn.probeOnly && (
        (op !== "ping" && op !== "handoff_status") ||
        !this.options.policy.verifyMacHandoffProbe?.(conn.peer)
      ))
    ) {
      sendReply({ id, ok: false, code: "forbidden", error: `Operation '${op}' is not authorized for tier '${conn.tier}'` });
      return;
    }

    try {
      const result = await this.options.onRequest(conn, op, params);
      sendReply({ id, ok: true, result });
    } catch (error) {
      const code = (error as { code?: string })?.code;
      sendReply({
        id,
        ok: false,
        ...(typeof code === "string" ? { code } : {}),
        error: error instanceof Error ? error.message : String(error),
      });
    }
  }

  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    for (const conn of this.connections.values()) conn.close();
    this.connections.clear();
    const bridge = this.winBridge;
    this.winBridge = null;
    if (bridge) {
      try { bridge.stdin?.end(); } catch { /* ignore */ }
      try { bridge.kill(); } catch { /* ignore */ }
    }
    const srv = this.server;
    this.server = null;
    if (srv) {
      await new Promise<void>((resolve) => srv.close(() => resolve()));
    }
    if (this.options.policy.platform !== "win32" && this.listeningSocketIdentity) {
      const expected = this.listeningSocketIdentity;
      this.listeningSocketIdentity = null;
      try {
        const st = lstatSync(this.listeningEndpoint);
        if (st.isSocket() && st.dev === expected.dev && st.ino === expected.ino) {
          unlinkSync(this.listeningEndpoint);
        }
      } catch { /* ignore */ }
    }
  }
}

export interface DaemonIpcClientOptions {
  endpoint: string;
  platform?: NodeJS.Platform;
  /** Optional downward-only role narrowing applied immediately on connect (e.g. `uninstall_stop`). */
  narrowRole?: IpcPrivilegeTier;
  /** Server peer verification policy: client verifies Daemon server identity BEFORE sending any sensitive op (R11). */
  verifyServerPeer?: (peer: PeerIdentity | null) => boolean;
  inspectServerSocket?: (socket: net.Socket) => Promise<PeerIdentity | null> | PeerIdentity | null;
  winIpcHelperPath?: string;
  onEvent?: (event: string, payload: unknown) => void;
  onClose?: () => void;
}

/**
 * Private OS-authenticated IPC client with reverse server-peer verification (R11).
 * Supports subscribe-before-snapshot without ever force-killing the Daemon on timeout.
 */
export class DaemonIpcClient {
  private socket: net.Socket | null = null;
  private winBridge: ChildProcess | null = null;
  private nextId = 0;
  private readonly pending = new Map<number, { resolve: (v: unknown) => void; reject: (e: Error) => void; timer: NodeJS.Timeout }>();
  private closed = false;

  constructor(private readonly options: DaemonIpcClientOptions) {}

  get isConnected(): boolean {
    return !this.closed && (this.socket !== null || this.winBridge !== null);
  }

  async connect(timeoutMs = 5_000): Promise<void> {
    const platform = this.options.platform ?? process.platform;
    if (platform === "win32" && this.options.winIpcHelperPath && existsSync(this.options.winIpcHelperPath)) {
      await this.connectViaWinBridge(this.options.winIpcHelperPath, timeoutMs);
    } else {
      await this.connectViaNet(platform, timeoutMs);
    }
    if (this.options.narrowRole) {
      await this.call("narrow_role", { role: this.options.narrowRole }, timeoutMs);
    }
  }

  private async connectViaWinBridge(helperPath: string, timeoutMs: number): Promise<void> {
    const child = spawn(helperPath, ["--connect", "--pipe", this.options.endpoint], {
      stdio: ["pipe", "pipe", "pipe"],
      windowsHide: true,
    });
    let buf = "";
    await new Promise<void>((resolve, reject) => {
      let connected = false;
      const timer = setTimeout(() => {
        if (!connected) {
          try { child.kill(); } catch { /* ignore */ }
          reject(new Error("Windows IPC client connect timed out"));
        }
      }, timeoutMs);
      timer.unref?.();

      const onLine = (line: string) => {
        if (!line.trim()) return;
        let frame: Record<string, unknown>;
        try {
          const parsed = JSON.parse(line) as unknown;
          if (!isPlainRecord(parsed)) return;
          frame = parsed;
        } catch {
          return;
        }
        if (frame.type === "connected") {
          const rawPeer = isPlainRecord(frame.peer) ? frame.peer : {};
          const peer: PeerIdentity = {
            pid: typeof rawPeer.pid === "number" ? rawPeer.pid : 0,
            sid: typeof rawPeer.sid === "string" ? rawPeer.sid : undefined,
            executablePath: typeof rawPeer.executablePath === "string" ? rawPeer.executablePath : null,
            authenticodeVerified: rawPeer.authenticodeVerified === true,
            signerThumbprint: typeof rawPeer.signerThumbprint === "string" ? rawPeer.signerThumbprint : null,
          };
          if (this.options.verifyServerPeer && !this.options.verifyServerPeer(peer)) {
            clearTimeout(timer);
            try { child.kill(); } catch { /* ignore */ }
            reject(new Error("Daemon server peer identity verification failed"));
            return;
          }
          connected = true;
          clearTimeout(timer);
          this.winBridge = child;
          resolve();
          return;
        }
        if (frame.type === "error" && !connected) {
          connected = true;
          clearTimeout(timer);
          try { child.kill(); } catch { /* ignore */ }
          reject(new Error(String(frame.error ?? "Windows IPC connect failed")));
          return;
        }
        if (frame.type === "message" && typeof frame.line === "string") {
          this.handleIncomingLine(frame.line);
        }
      };

      child.stdout.setEncoding("utf8");
      child.stdout.on("data", (chunk: string) => {
        buf += chunk;
        let idx = buf.indexOf("\n");
        while (idx >= 0) {
          const line = buf.slice(0, idx).replace(/\r$/, "");
          buf = buf.slice(idx + 1);
          onLine(line);
          idx = buf.indexOf("\n");
        }
      });
      child.once("error", (err) => {
        if (!connected) {
          connected = true;
          clearTimeout(timer);
          reject(err);
        }
      });
      child.once("exit", () => {
        if (!connected) {
          connected = true;
          clearTimeout(timer);
          reject(new Error("Windows IPC client exited before connecting"));
        }
        if (this.winBridge === child) {
          this.winBridge = null;
          this.failAllPending("IPC connection closed");
          this.options.onClose?.();
        }
      });
    });
  }

  private async connectViaNet(platform: NodeJS.Platform, timeoutMs: number): Promise<void> {
    const socket = await new Promise<net.Socket>((resolve, reject) => {
      const sock = net.connect(this.options.endpoint);
      const timer = setTimeout(() => {
        sock.destroy();
        reject(new Error("IPC connect timed out"));
      }, timeoutMs);
      timer.unref?.();
      sock.once("connect", () => {
        clearTimeout(timer);
        resolve(sock);
      });
      sock.once("error", (err) => {
        clearTimeout(timer);
        reject(err);
      });
    });

    if (this.options.verifyServerPeer) {
      let peer: PeerIdentity | null = null;
      if (this.options.inspectServerSocket) {
        peer = await this.options.inspectServerSocket(socket);
      } else if (platform === "darwin") {
        const inspector = loadMacUnixPeerInspector();
        const fd = (socket as unknown as { _handle?: { fd?: number } })._handle?.fd;
        if (inspector && typeof fd === "number" && fd >= 0) peer = inspector(fd);
      }
      if (!this.options.verifyServerPeer(peer)) {
        socket.destroy();
        throw new Error("Daemon server peer identity verification failed");
      }
    }

    this.socket = socket;
    socket.setEncoding("utf8");
    let buf = "";
    socket.on("data", (chunk: string) => {
      buf += chunk;
      if (buf.length > MAX_IPC_LINE_BYTES) {
        socket.destroy();
        return;
      }
      let idx = buf.indexOf("\n");
      while (idx >= 0) {
        const line = buf.slice(0, idx).replace(/\r$/, "");
        buf = buf.slice(idx + 1);
        this.handleIncomingLine(line);
        idx = buf.indexOf("\n");
      }
    });
    socket.on("error", () => { /* handled by close */ });
    socket.once("close", () => {
      if (this.socket === socket) {
        this.socket = null;
        this.failAllPending("IPC connection closed");
        this.options.onClose?.();
      }
    });
  }

  private handleIncomingLine(line: string): void {
    if (!line.trim()) return;
    let parsed: unknown;
    try {
      parsed = JSON.parse(line);
    } catch {
      return;
    }
    if (!isPlainRecord(parsed)) return;
    if (typeof parsed.event === "string") {
      this.options.onEvent?.(parsed.event, parsed.payload);
      return;
    }
    if (typeof parsed.id === "number") {
      const waiter = this.pending.get(parsed.id);
      if (!waiter) return;
      this.pending.delete(parsed.id);
      clearTimeout(waiter.timer);
      if (parsed.ok === true) {
        waiter.resolve(parsed.result);
      } else {
        const err = Object.assign(
          new Error(typeof parsed.error === "string" ? parsed.error : "IPC call failed"),
          typeof parsed.code === "string" ? { code: parsed.code } : undefined,
        );
        waiter.reject(err);
      }
    }
  }

  call<T = unknown>(op: DaemonIpcOp, params: Record<string, unknown> = {}, timeoutMs = 15_000): Promise<T> {
    if (!this.isConnected) return Promise.reject(new Error("IPC client is not connected"));
    const id = ++this.nextId;
    const payload = JSON.stringify({ id, op, params });
    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => {
        if (!this.pending.delete(id)) return;
        reject(Object.assign(new Error(`IPC request '${op}' timed out`), { code: "timeout" }));
      }, timeoutMs);
      timer.unref?.();
      this.pending.set(id, { resolve: resolve as (v: unknown) => void, reject, timer });
      try {
        if (this.winBridge?.stdin && !this.winBridge.stdin.destroyed) {
          this.winBridge.stdin.write(`${JSON.stringify({ type: "send", line: payload })}\n`);
        } else if (this.socket && !this.socket.destroyed) {
          this.socket.write(`${payload}\n`);
        } else {
          throw new Error("IPC transport unavailable");
        }
      } catch (err) {
        this.pending.delete(id);
        clearTimeout(timer);
        reject(err instanceof Error ? err : new Error(String(err)));
      }
    });
  }

  private failAllPending(reason: string): void {
    for (const [id, entry] of Array.from(this.pending.entries())) {
      this.pending.delete(id);
      clearTimeout(entry.timer);
      entry.reject(new Error(reason));
    }
  }

  close(): void {
    this.closed = true;
    this.failAllPending("IPC client closed");
    if (this.socket) {
      try { this.socket.destroy(); } catch { /* ignore */ }
      this.socket = null;
    }
    if (this.winBridge) {
      try { this.winBridge.stdin?.end(); } catch { /* ignore */ }
      try { this.winBridge.kill(); } catch { /* ignore */ }
      this.winBridge = null;
    }
  }
}
