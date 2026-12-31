// The computer side of the Claude hooks (plan 7.1 and 7.3): a listener on a
// local named pipe / unix socket that the plugin's hook.mjs talks to. A
// permission prompt or an AskUserQuestion of a Claude session that nex_bot
// started becomes a `cli.request` for Core; the answer Core relays comes back
// through `answer()` and is handed to the waiting hook. Turn ends (the Stop
// hook, a status change, a Codex task_complete) become `cli.turn`.
//
// Claude's native permission prompt can be answered while PermissionRequest
// waits. PreToolUse collects questions before that prompt. When the feature is
// paused or off, the token is wrong or the request expires, the hook passes.
// When only the link to Core drops, the request stays open and is announced
// again once Core is back, so the card still reaches the phone.
import { createHmac, randomBytes, randomUUID, timingSafeEqual } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, readFileSync, renameSync, unlinkSync, writeFileSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  CLI_LIMITS,
  cliRef,
  isAgentMessageRequestId,
  parseCliRef,
  type CliOpArgs,
  type CliRequestQuestion,
  type CliRequestResolvedBy,
  type CliSessionRef,
  type CliTurnReason,
  type DeviceCliMessage,
} from "../../../shared/cli-agents.ts";
import { nexMessageArgsError } from "../../../shared/cli-message-args.mjs";
import { nexPoolArgsError } from "../../../shared/cli-pool-args.mjs";
import { detectDirectAgentCliBypass, directAgentCliBypassError, isTeamBindingId, parsePureNexCommand } from "../../../shared/cli-team.ts";
import { isAllowedNativeCommand, isNativeMutatingCommand, NATIVE_HOOK_TEAM_COMMANDS, parseNativeCallerEvidence, type NativeCallerEvidence } from "./native-identity.ts";
import { CLAUDE_NEX_MCP_SERVER, isPathWithinWorkspace, isSafeAutoApproveNexCommand, NEX_MCP_TOOL_NAMES } from "./team-cli.ts";
import { clipUnits, summarizeInput } from "./items.ts";
import { quietPortCandidates, systemPortRanges, type SystemPortRanges } from "./quiet-port.ts";

/** Persisted quiet HTTP fallback port state keyed by scopeKey for surviving terminals (R09 / S2.33). */
interface HookHttpScopeEntry {
  port: number;
  updatedAt: number;
  /** Temporary fallback ports handed out during a primary port conflict, preserved for restart recovery (S2.33). */
  fallbackPorts?: number[];
}
interface HookHttpStateV2 {
  version: 2;
  scopes: Record<string, HookHttpScopeEntry>;
}
export interface HookHttpPortConflict {
  scopeKey: string;
  expectedPort: number;
  activePort: number;
}
const HOOK_HTTP_DEFAULT_SCOPE = "__default__";
const HOOK_HTTP_REBIND_DELAYS_MS = [0, 250, 500, 1000, 2000];
const HOOK_HTTP_QUIET_TRIES = 12;

/** A request stays open this long. Claude Code ends the hook at 1800 s (hooks.json), so ours ends first. */
export const REQUEST_TTL_MS = 1_790_000;
const FIRST_LINE_MS = 10_000;
const LINE_LIMIT = 1024 * 1024;
const TURN_DEDUPE_MS = 10_000;

export class HookError extends Error {
  constructor(readonly code: "not_found" | "invalid", message?: string) {
    super(message ?? code);
  }
}

type Emit = (message: DeviceCliMessage) => boolean;

/** The plugin directory: NEX_CLI_PLUGIN_PATH, then `cli-agents-plugin/` beside the executor's
 * `client-node/` folder (the packaged layout, like herdr-core), then `plugin/` next to this
 * source file. Null when none has a plugin manifest. */
export function locateHookPlugin(options: { env?: NodeJS.ProcessEnv; moduleUrl?: string } = {}): string | null {
  const env = options.env ?? process.env;
  const here = path.dirname(fileURLToPath(options.moduleUrl ?? import.meta.url));
  const candidates = [env.NEX_CLI_PLUGIN_PATH?.trim(), path.resolve(here, "..", "cli-agents-plugin"), path.join(here, "plugin")];
  for (const candidate of candidates) {
    if (candidate && existsSync(path.join(candidate, ".claude-plugin", "plugin.json"))) return path.resolve(candidate);
  }
  return null;
}

/** The hook events of the plugin and how each runs (as in plugin/hooks/hooks.json). */
const HOOK_EVENTS = [
  { event: "PreToolUse", mode: "question", matcher: "AskUserQuestion", timeout: 1800, async: false },
  { event: "PreToolUse", mode: "nex_pre", matcher: `Bash|PowerShell|mcp__${CLAUDE_NEX_MCP_SERVER}__.*`, timeout: 10, async: false },
  { event: "PermissionRequest", mode: "permission", matcher: "*", timeout: 1800, async: false },
  { event: "PostToolUse", mode: "post", matcher: "*", timeout: 10, async: true },
  { event: "Stop", mode: "stop", matcher: undefined, timeout: 10, async: true },
] as const;

/** The hooks.json Windows terminals get. Claude Code on Windows runs a hook command in Git Bash when it
 * finds one and in PowerShell otherwise, where the POSIX command of plugin/hooks/hooks.json does not
 * parse (and a failing PermissionRequest hook then denies the call). `shell: "powershell"` runs it in
 * PowerShell either way; it always exits 0, so a hook that cannot reach nex_bot leaves the prompt to the
 * terminal. Checked with Claude Code 2.1.331 on Windows 11, with and without Git Bash.
 *
 * NEXBOT_HOOK_NODE is the client executable, a GUI-subsystem program, and Windows PowerShell does not wait
 * for one: without the pipe it exited before hook.mjs started, Claude Code took the silent exit as "no
 * decision", and an AskUserQuestion then reached nex_bot twice (PreToolUse and PermissionRequest).
 * Piping the output makes PowerShell wait for the hook and pass its answer on; stdin still reaches it.
 * hook.mjs writes ASCII only, so PowerShell's console encoding cannot change the answer. */
export function windowsHooksJson(): string {
  const hooks: Record<string, unknown[]> = {};
  for (const entry of HOOK_EVENTS) {
    const command = `if ($env:NEXBOT_HOOK_NODE) { $env:ELECTRON_RUN_AS_NODE = '1'; & $env:NEXBOT_HOOK_NODE "\${CLAUDE_PLUGIN_ROOT}/hooks/hook.mjs" ${entry.mode} | Write-Output }; exit 0`;
    (hooks[entry.event] ??= []).push({
      ...(entry.matcher ? { matcher: entry.matcher } : {}),
      hooks: [{ type: "command", shell: "powershell", command, ...(entry.async ? { async: true } : {}), timeout: entry.timeout }],
    });
  }
  return JSON.stringify({ hooks }, null, 2) + "\n";
}

/** The plugin a Claude terminal on this platform gets: the shipped one on macOS and Linux; on Windows a copy
 * in `dataDir` whose hooks.json runs in PowerShell (see windowsHooksJson). Files are rewritten only when they
 * differ. Falls back to the shipped plugin when the copy cannot be written. */
export function platformPlugin(source: string, dataDir: string, platform: NodeJS.Platform = process.platform): string {
  if (platform !== "win32") return source;
  const target = path.join(dataDir, "cli-agents-plugin");
  try {
    const skillSource = path.join(source, "skills", "nex", "SKILL.md");
    const files: Array<{ to: string; text: string }> = [
      { to: path.join(".claude-plugin", "plugin.json"), text: readFileSync(path.join(source, ".claude-plugin", "plugin.json"), "utf8") },
      { to: path.join("hooks", "hook.mjs"), text: readFileSync(path.join(source, "hooks", "hook.mjs"), "utf8") },
      { to: path.join("hooks", "hooks.json"), text: windowsHooksJson() },
      ...(existsSync(skillSource) ? [{ to: path.join("skills", "nex", "SKILL.md"), text: readFileSync(skillSource, "utf8") }] : []),
    ];
    for (const file of files) {
      const to = path.join(target, file.to);
      let current: string | null = null;
      try {
        current = readFileSync(to, "utf8");
      } catch {
        // not written yet
      }
      if (current === file.text) continue;
      mkdirSync(path.dirname(to), { recursive: true });
      const temp = `${to}.${process.pid}.tmp`;
      writeFileSync(temp, file.text);
      renameSync(temp, to);
    }
    return target;
  } catch {
    return source;
  }
}

// ---------------------------------------------------------------------------
// Turn ends

export type TurnSource = "claude-error" | "stop" | "status" | "codex";

export interface TurnReportOptions {
  endedAt?: number;
  error?: string;
  /** Native harness turn ID (e.g. Codex turn_id) for exact cross-source deduplication. */
  turnId?: string;
}

const MAX_TRACKED_TURN_REFS = 1024;
const MAX_TRACKED_TURN_IDS_PER_REF = 64;
const MAX_TRACKED_COUNT_REFS = 4096;

/** Numbers the turns of each session and reports `cli.turn` once per turn end,
 * whichever of the hook, the status fallback and the Codex rollout saw it. */
export class TurnTracker {
  private readonly last = new Map<string, { at: number; endedAt: number; source: TurnSource }>();
  private readonly counts = new Map<string, number>();
  private readonly seenTurnIds = new Map<string, Set<string>>();

  constructor(
    private readonly emit: Emit,
    private readonly now: () => number = Date.now,
    private readonly dedupeMs = TURN_DEDUPE_MS,
  ) {}

  /** Whether this native turn ID has already been reported for `ref`. */
  hasReportedTurn(ref: CliSessionRef, turnId: string | undefined): boolean {
    const id = turnId?.trim();
    return Boolean(id && this.seenTurnIds.get(ref)?.has(id));
  }

  private rememberTurnId(ref: CliSessionRef, turnId: string): void {
    let seen = this.seenTurnIds.get(ref);
    if (seen) {
      this.seenTurnIds.delete(ref);
    } else {
      seen = new Set<string>();
    }
    this.seenTurnIds.set(ref, seen);
    if (this.seenTurnIds.size > MAX_TRACKED_TURN_REFS) {
      const oldestRef = this.seenTurnIds.keys().next().value;
      if (oldestRef !== undefined) this.seenTurnIds.delete(oldestRef);
    }
    seen.delete(turnId);
    seen.add(turnId);
    if (seen.size > MAX_TRACKED_TURN_IDS_PER_REF) {
      const oldestId = seen.values().next().value;
      if (oldestId !== undefined) seen.delete(oldestId);
    }
  }

  /** Returns false when nothing was sent (a repeat, or no link to Core). */
  report(ref: CliSessionRef, reason: CliTurnReason, source: TurnSource, options: TurnReportOptions = {}): boolean {
    const at = this.now();
    const endedAt = options.endedAt ?? at;
    const turnId = options.turnId?.trim() || undefined;
    const previous = this.last.get(ref);
    if (turnId) {
      const seen = this.seenTurnIds.get(ref);
      if (seen?.has(turnId)) {
        this.seenTurnIds.delete(ref);
        this.seenTurnIds.set(ref, seen);
        return false;
      }
    } else if (previous) {
      if (endedAt <= previous.endedAt) return false;
      // The status fallback guesses; any report close before it is the real one. A Stop hook that
      // comes right after the fallback is the same turn.
      if (source === "status" && at - previous.at < this.dedupeMs) return false;
      if (source === "stop" && (previous.source === "status" || previous.source === "claude-error") && at - previous.at < 5000) return false;
    }
    const turn = (this.counts.get(ref) ?? 0) + 1;
    const sent = this.emit({
      type: "cli.turn",
      ref,
      turn,
      endedAt,
      reason,
      ...(options.error ? { error: clipUnits(options.error, CLI_LIMITS.turnError) } : {}),
    });
    if (!sent) return false;
    this.counts.delete(ref);
    this.counts.set(ref, turn);
    if (this.counts.size > MAX_TRACKED_COUNT_REFS) {
      const oldest = this.counts.keys().next().value;
      if (oldest !== undefined) this.counts.delete(oldest);
    }
    this.last.delete(ref);
    this.last.set(ref, { at, endedAt: previous ? Math.max(previous.endedAt, endedAt) : endedAt, source });
    if (this.last.size > MAX_TRACKED_COUNT_REFS) {
      const oldest = this.last.keys().next().value;
      if (oldest !== undefined) this.last.delete(oldest);
    }
    if (turnId) this.rememberTurnId(ref, turnId);
    return true;
  }

  forget(ref: CliSessionRef): void {
    this.last.delete(ref);
    this.counts.delete(ref);
    this.seenTurnIds.delete(ref);
  }

  clear(): void {
    this.last.clear();
    this.counts.clear();
    this.seenTurnIds.clear();
  }
}

// ---------------------------------------------------------------------------
// The hook server

export interface HookTeamResult {
  ok: boolean;
  text?: string;
  data?: Record<string, unknown>;
  error?: string;
  uncertain?: boolean;
  status?: "unknown";
  requestId?: string;
}

export interface HookServerEndpointStatus {
  listening: boolean;
  expectedPipe: string;
  actualPipe: string | null;
  pipeReclaimed: boolean;
  httpEnabled: boolean;
  expectedHttpPort: number | null;
  actualHttpPort: number | null;
  expectedHttpUrl: string | null;
  actualHttpUrl: string | null;
  httpReclaimed: boolean;
  reclaimed: boolean;
}

export interface HookServerOptions {
  /** Where `hook-secret` lives. */
  dir: string;
  emit: Emit;
  turns: TurnTracker;
  /** The feature is on and not paused: otherwise every hook passes. */
  active: () => boolean;
  /** Core is reachable. While it is not, prompts wait and are announced by `relink()`. Default: `active`. */
  linked?: () => boolean;
  /** Core socket is open for native token authentication (may be true during v2 handshake before `markSynced`). Default: `linked`. */
  nativeLinked?: () => boolean;
  /** The session runs in a live nex_bot terminal. A token of any other session is refused. */
  isLive: (ref: CliSessionRef) => boolean;
  /** Live sessions allowed to call `nex` (includes ACP / Codex terminals). Defaults to `isLive`. */
  isTeamLive?: (ref: CliSessionRef) => boolean;
  /** Authoritative working directory of a live session (for ask-mode `--file` scope checks). */
  sessionCwd?: (ref: CliSessionRef) => string | undefined;
  /** Whether ask-mode auto-allows standalone `nex` commands and NexBot MCP tools in Claude PreToolUse. */
  allowNexInAsk?: () => boolean;
  /** Whether to deny direct shell/PowerShell invocations of claude/codex/agy (active when dispatchMode !== "off"). */
  teamGuard?: () => boolean;
  /** Marks unbound workers for lead-only command checks and bypass errors. */
  isWorker?: (ref: CliSessionRef) => boolean;
  /** Forwarded `nex` collaboration command from a managed session to Core. */
  teamCall?: (
    ref: CliSessionRef,
    command: string,
    args: Record<string, unknown>,
    requestId?: string,
    options?: { signal?: AbortSignal },
  ) => Promise<HookTeamResult>;
  /** Forwarded native-session collaboration command (team / hook pull only; resolved against local discovery). */
  nativeCall?: (
    command: string,
    args: Record<string, unknown>,
    caller: NativeCallerEvidence,
    context: { requestId?: string; isTokenValid: () => boolean },
  ) => Promise<HookTeamResult>;
  /** Forwarded `nex secret` command from a managed session to Core (never logged). */
  secretCall?: (ref: CliSessionRef, command: string, args: Record<string, unknown>, requestId?: string) => Promise<HookTeamResult>;
  /** Forwarded `nex todo` command from a managed session to Core. */
  todoCall?: (ref: CliSessionRef, command: string, args: Record<string, unknown>, requestId?: string) => Promise<HookTeamResult>;
  memoryCall?: (ref: CliSessionRef, command: string, args: Record<string, unknown>, requestId?: string) => Promise<HookTeamResult>;
  kbCall?: (ref: CliSessionRef, command: string, args: Record<string, unknown>, requestId?: string) => Promise<HookTeamResult>;
  /** Bind a loopback HTTP fallback on a persisted quiet port (used when Windows restricted sandbox blocks named pipes, R09). */
  enableHttpFallback?: boolean;
  /** Authenticated scopeKey binding the persisted HTTP fallback port file (`hook-http.json`). */
  scopeKey?: string;
  /** Delays before retrying a previously persisted HTTP fallback port on restart (tests shorten them). */
  rebindDelaysMs?: readonly number[];
  /** System dynamic/excluded port ranges provider (tests pass deterministic ranges). */
  portRanges?: () => Promise<SystemPortRanges>;
  platform?: NodeJS.Platform;
  /** Directory of the unix socket. Default: the temp directory. */
  socketDir?: string;
  ttlMs?: number;
  now?: () => number;
  log?: (level: "debug" | "info" | "warn" | "error", message: string) => void;
}

interface Pending {
  id: string;
  ref: CliSessionRef;
  tool: string;
  toolUseId?: string;
  canonical: string;
  questions?: CliRequestQuestion[];
  isQuestion: boolean;
  /** Claude Code offered session rules for this prompt (permission_suggestions), so "always" can be answered */
  always: boolean;
  message: Extract<DeviceCliMessage, { type: "cli.request" }>;
  /** The hooks waiting on this card. Claude can ask about one AskUserQuestion twice (PreToolUse, then
   * PermissionRequest once it stopped waiting for the first), and both share the one card. */
  sockets: net.Socket[];
  timer: NodeJS.Timeout;
  done: boolean;
  /** True once `cli.request` was successfully emitted to Core on an active link. */
  announced: boolean;
}

/** `always`: hook.mjs applies the prompt's own permission_suggestions for the rest of the session. */
type Reply = { decision: "allow" | "deny" | "pass"; message?: string; answers?: Record<string, string>; always?: boolean };

interface HookInput {
  cwd?: unknown;
  tool_name?: unknown;
  tool_use_id?: unknown;
  tool_input?: unknown;
  permission_suggestions?: unknown;
}

/** The tool's arguments as a card shows them: indented JSON, a string as it is. */
export function requestDetail(input: unknown): string | undefined {
  if (input === undefined || input === null) return undefined;
  let text: string;
  try {
    text = typeof input === "string" ? input : (JSON.stringify(input, null, 2) ?? "");
  } catch {
    return undefined;
  }
  if (!text || text === "{}") return undefined;
  return clipUnits(text, CLI_LIMITS.requestDetail);
}

const isRec = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);

function claimsTeamBinding(message: Record<string, unknown>): boolean {
  return "_teamBinding" in message || (isRec(message.args) && "_teamBinding" in message.args) ||
    (isRec(message.caller) && "_teamBinding" in message.caller);
}

function leadPoolCommand(command: string | null | undefined): boolean {
  return command === "pool" || command === "park" || command === "status";
}

function canonical(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonical).join(",")}]`;
  if (isRec(value)) {
    return `{${Object.keys(value)
      .sort()
      .map((key) => `${JSON.stringify(key)}:${canonical(value[key])}`)
      .join(",")}}`;
  }
  return JSON.stringify(value) ?? "null";
}

/** The questions of an AskUserQuestion, or null when they do not fit what Core accepts (the card is then skipped). */
function questionsOf(input: unknown): CliRequestQuestion[] | null {
  if (!isRec(input) || !Array.isArray(input.questions)) return null;
  const list = input.questions;
  if (list.length < 1 || list.length > CLI_LIMITS.requestQuestions) return null;
  const out: CliRequestQuestion[] = [];
  const seen = new Set<string>();
  for (const entry of list) {
    if (!isRec(entry) || typeof entry.question !== "string" || !entry.question || entry.question.length > CLI_LIMITS.requestQuestion) return null;
    if (seen.has(entry.question) || entry.question === "__proto__") return null;
    seen.add(entry.question);
    if (!Array.isArray(entry.options) || entry.options.length > CLI_LIMITS.requestOptions) return null;
    const options: CliRequestQuestion["options"] = [];
    for (const option of entry.options) {
      if (!isRec(option) || typeof option.label !== "string" || !option.label || option.label.length > CLI_LIMITS.requestOption) return null;
      options.push({
        label: option.label,
        ...(typeof option.description === "string" && option.description ? { description: clipUnits(option.description, CLI_LIMITS.requestDescription) } : {}),
      });
    }
    out.push({
      question: entry.question,
      ...(typeof entry.header === "string" && entry.header ? { header: clipUnits(entry.header, CLI_LIMITS.requestOption) } : {}),
      options,
      ...(entry.multiSelect === true ? { multiSelect: true } : {}),
    });
  }
  return out;
}

interface WorkerBinding {
  readonly id: string;
  readonly generation: string;
}

interface ManagedCaller {
  ref: CliSessionRef;
  binding?: WorkerBinding;
}

export class HookServer {
  private readonly platform: NodeJS.Platform;
  private readonly secret: Buffer;
  private readonly pipePath: string;
  private readonly pending = new Map<string, Pending>();
  /** closes Core did not hear because the link was down; deduped by id and flushed on relink() */
  private readonly unsent = new Map<string, CliRequestResolvedBy>();
  private readonly sockets = new Set<net.Socket>();
  private readonly refAliases = new Map<string, CliSessionRef>();
  private readonly bindingFile: string;
  private readonly workerBindings = new Map<string, WorkerBinding>();
  private server: net.Server | null = null;
  private httpServer: http.Server | null = null;
  private httpExtraServers: Array<{ server: http.Server; port: number }> = [];
  private httpAddress: string | null = null;
  private httpBoundPort: number | null = null;
  private initialSavedHttpPort: number | null = null;
  private httpConflict: HookHttpPortConflict | null = null;
  private starting: Promise<void> | null = null;
  private closed = false;
  private refused = 0;
  private nativeToken: string | null = null;
  private nativeTokenEpoch = 0;

  /** Issues a fresh link-scoped native token, structurally isolated from managed session tokens. */
  issueNativeToken(): string {
    this.nativeTokenEpoch += 1;
    this.nativeToken = `native.${randomBytes(32).toString("hex")}`;
    return this.nativeToken;
  }

  /** Immediately revokes the active native token (on link loss, relink rotation, scope switch, or close). */
  revokeNativeToken(): void {
    this.nativeToken = null;
    this.nativeTokenEpoch += 1;
  }

  private acceptsNativeToken(token: unknown): boolean {
    if (
      !this.nativeToken ||
      typeof token !== "string" ||
      token.length !== this.nativeToken.length ||
      !this.isNativeLinked() ||
      !this.options.active() ||
      this.closed
    ) {
      return false;
    }
    const given = Buffer.from(token);
    const expected = Buffer.from(this.nativeToken);
    return given.length === expected.length && timingSafeEqual(given, expected);
  }

  private async invokeNativeCall(
    tokenEpoch: number,
    command: unknown,
    args: unknown,
    rawCaller: unknown,
    requestId?: string,
  ): Promise<HookTeamResult> {
    const isTokenValid = () =>
      !this.closed &&
      this.options.active() &&
      this.isNativeLinked() &&
      this.nativeToken !== null &&
      this.nativeTokenEpoch === tokenEpoch;
    if (!isTokenValid()) {
      this.refused += 1;
      return { ok: false, error: "原生会话凭据已失效，请检查本机 NexBot 连接状态" };
    }
    if (typeof command !== "string" || !isRec(args)) {
      return { ok: false, error: "协作命令参数无效" };
    }
    if (args.ref !== undefined || args.native !== undefined) {
      this.refused += 1;
      return { ok: false, error: "不允许在命令参数中指定会话身份或原生标志" };
    }
    const caller = parseNativeCallerEvidence(rawCaller);
    if (!caller) {
      this.refused += 1;
      return { ok: false, error: "缺少有效的原生会话身份证据，已拒绝调用" };
    }
    if (!isAllowedNativeCommand(caller.source, command)) {
      this.refused += 1;
      return { ok: false, error: `原生会话不支持命令: ${command}` };
    }
    const error = nexPoolArgsError(command, args);
    if (error) return { ok: false, error };
    if (!this.options.nativeCall) {
      return { ok: false, error: "原生协作功能未就绪" };
    }
    try {
      const result = await this.options.nativeCall(command, args, caller, { requestId, isTokenValid });
      if (!isTokenValid()) {
        const effectiveId = result.requestId ?? requestId;
        const alreadyUncertain = result.uncertain === true || result.status === "unknown";
        if (alreadyUncertain || (isNativeMutatingCommand(command, args) && result.ok === true)) {
          const base = "操作已发出但连接或登录状态已变更，结果未知，请勿重复派发，请运行 `nex status` 或 `nex inbox` 核对状态";
          return {
            ok: false,
            status: "unknown",
            uncertain: true,
            ...(effectiveId ? { requestId: effectiveId } : {}),
            error: effectiveId ? `${base}（requestId: ${effectiveId}）` : base,
          };
        }
        return {
          ok: false,
          ...(effectiveId ? { requestId: effectiveId } : {}),
          error: "NexBot 连接或登录状态已变更，请求未发出",
        };
      }
      return result;
    } catch (error) {
      return { ok: false, error: error instanceof Error ? error.message : "原生协作命令执行失败" };
    }
  }

  constructor(private readonly options: HookServerOptions) {
    this.platform = options.platform ?? process.platform;
    this.secret = loadSecret(options.dir);
    this.bindingFile = path.join(options.dir, `hook-workers-${this.mac("worker-scope", this.scopeKey)}.json`);
    this.loadWorkerBindings();
    const name = `nexbot-hook-${this.mac("pipe", "").slice(0, 16)}`;
    this.pipePath = this.platform === "win32" ? `\\\\.\\pipe\\${name}` : path.join(options.socketDir ?? os.tmpdir(), `${name}.sock`);
  }

  /** The address hook.mjs and `nex` connect to (NEXBOT_HOOK_PIPE / NEX_PIPE). */
  get pipe(): string {
    return this.pipePath;
  }

  /** Optional loopback HTTP fallback URL (NEX_HTTP) for restricted sandboxes. */
  get httpUrl(): string | null {
    return this.httpAddress;
  }

  /** Bound loopback HTTP fallback port when active, else null. */
  get httpPort(): number | null {
    return this.httpBoundPort;
  }

  /** All bound loopback HTTP fallback ports (primary + recovered conflict-era fallback ports) (S2.33). */
  get httpPorts(): number[] {
    const out: number[] = [];
    if (this.httpBoundPort !== null) out.push(this.httpBoundPort);
    for (const extra of this.httpExtraServers) {
      if (!out.includes(extra.port)) out.push(extra.port);
    }
    return out;
  }

  /** Scope key this HookServer instance belongs to (S2.33). */
  get scopeKey(): string {
    return this.options.scopeKey ?? HOOK_HTTP_DEFAULT_SCOPE;
  }

  /** Set when a previously persisted port could not be reclaimed and a fallback port was chosen without overwriting the saved mapping (S2.33). */
  get httpPortConflict(): HookHttpPortConflict | null {
    return this.httpConflict;
  }

  /** Reports whether pipe and persisted HTTP fallback endpoints were successfully reclaimed for surviving terminals (R09). */
  endpointStatus(): HookServerEndpointStatus {
    const listening = this.server !== null && !this.closed;
    const httpEnabled = this.options.enableHttpFallback ?? this.platform === "win32";
    const expectedHttpPort = this.initialSavedHttpPort;
    const actualHttpPort = !this.closed ? this.httpBoundPort : null;
    const pipeReclaimed = listening;
    const httpReclaimed = !httpEnabled
      ? true
      : expectedHttpPort !== null
        ? actualHttpPort === expectedHttpPort && this.httpConflict === null
        : actualHttpPort !== null;
    return {
      listening,
      expectedPipe: this.pipePath,
      actualPipe: listening ? this.pipePath : null,
      pipeReclaimed,
      httpEnabled,
      expectedHttpPort,
      actualHttpPort,
      expectedHttpUrl: expectedHttpPort !== null ? `http://127.0.0.1:${expectedHttpPort}` : null,
      actualHttpUrl: !this.closed ? this.httpAddress : null,
      httpReclaimed,
      reclaimed: pipeReclaimed && httpReclaimed,
    };
  }

  /** How many connections were turned away for a bad token. */
  get refusals(): number {
    return this.refused;
  }

  get pendingCount(): number {
    return this.pending.size;
  }

  /** Open requests of one session. */
  pendingFor(ref: CliSessionRef): number {
    let count = 0;
    for (const pending of this.pending.values()) if (pending.ref === ref) count += 1;
    return count;
  }

  private linked(): boolean {
    return (this.options.linked ?? this.options.active)();
  }

  private isNativeLinked(): boolean {
    return (this.options.nativeLinked ?? this.options.linked ?? this.options.active)();
  }

  private log(level: "debug" | "info" | "warn" | "error", message: string): void {
    try {
      this.options.log?.(level, `hooks: ${message}`);
    } catch {
      // logging must not break the server
    }
  }

  private mac(purpose: string, value: string): string {
    return createHmac("sha256", this.secret).update(`nexbot-hook\0${purpose}\0${value}`).digest("hex");
  }

  // A terminal can survive a bridge restart. Keep only the last generation per
  // ref, indexed by a keyed digest, never a session token or a raw session id.
  private loadWorkerBindings(): void {
    let raw: string;
    try {
      raw = readFileSync(this.bindingFile, "utf8");
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === "ENOENT") return;
      throw error;
    }
    try {
      const state: unknown = JSON.parse(raw);
      if (!isRec(state) || state.version !== 1 || !isRec(state.bindings) ||
          state.mac !== this.mac("worker-state", JSON.stringify([this.scopeKey, state.bindings]))) {
        throw new Error();
      }
      for (const [key, value] of Object.entries(state.bindings)) {
        if (!/^[0-9a-f]{64}$/.test(key) || !isRec(value) || !isTeamBindingId(value.id) ||
            typeof value.generation !== "string" || !/^[0-9a-f]{32}$/.test(value.generation)) throw new Error();
        this.workerBindings.set(key, { id: value.id, generation: value.generation });
      }
    } catch {
      // Never quietly fall back to accepting the pre-resume credentials.
      throw new HookError("invalid", "工人绑定记录无效");
    }
  }

  /** Called after the old managed process exits, before issuing the new launch's credentials. */
  bindTeamWorker(ref: CliSessionRef, bindingId: string): void {
    if (this.closed || !parseCliRef(ref) || !isTeamBindingId(bindingId)) {
      throw new HookError("invalid", "工人绑定无效");
    }
    const key = this.mac("worker-ref", ref);
    const binding = { id: bindingId, generation: randomBytes(16).toString("hex") };
    const bindings = Object.fromEntries(this.workerBindings);
    bindings[key] = binding;
    const mac = this.mac("worker-state", JSON.stringify([this.scopeKey, bindings]));
    const temp = `${this.bindingFile}.${randomUUID()}.tmp`;
    try {
      writeFileSync(temp, JSON.stringify({ version: 1, bindings, mac }), { mode: 0o600, flag: "wx" });
      renameSync(temp, this.bindingFile);
    } catch (error) {
      try { unlinkSync(temp); } catch { /* ignore */ }
      throw error;
    }
    this.workerBindings.set(key, binding);
    this.refAliases.delete(ref);
    for (const pending of this.pending.values()) {
      if (pending.ref === ref) this.finish(pending, "gone", { decision: "pass" });
    }
  }

  private workerBinding(ref: CliSessionRef): WorkerBinding | undefined {
    return this.workerBindings.size ? this.workerBindings.get(this.mac("worker-ref", ref)) : undefined;
  }

  /** A previously bound ref must not be reopened as an ordinary session, even after restart. */
  hasTeamBinding(ref: CliSessionRef): boolean {
    return this.workerBinding(ref) !== undefined;
  }

  private credential(purpose: "session" | "token", ref: CliSessionRef): { mac: string; caller: ManagedCaller } {
    const binding = this.workerBinding(ref);
    const mac = binding
      ? this.mac(`worker-${purpose}`, JSON.stringify([this.scopeKey, ref, binding.id, binding.generation]))
      : this.mac(purpose, ref);
    return { mac, caller: { ref, binding } };
  }

  private verifyCredential(purpose: "session" | "token", ref: CliSessionRef, signature: string): ManagedCaller | null {
    // Return exactly the identity used to verify the MAC. Later callbacks,
    // permission re-announcements and queue retries must never look it up afresh.
    const { mac, caller } = this.credential(purpose, ref);
    const given = Buffer.from(signature);
    const expected = Buffer.from(mac);
    return given.length === expected.length && timingSafeEqual(given, expected) ? caller : null;
  }

  /** The token of one session: `<mac>.<native id>` (Claude hooks). It is only good while the session's terminal lives. */
  tokenFor(ref: CliSessionRef): string {
    return `${this.credential("token", ref).mac}.${ref.slice(ref.indexOf(":") + 1)}`;
  }

  /** Engine-qualified session credential for `NEX_SESSION` (works for claude, codex, and agy). */
  sessionTokenFor(ref: CliSessionRef): string {
    return `${this.credential("session", ref).mac}.${ref}`;
  }

  /** The variables the terminal of a Claude session gets. */
  environment(ref: CliSessionRef, node: string): Record<string, string> {
    return { NEXBOT_HOOK_NODE: node, NEXBOT_HOOK_PIPE: this.pipePath, NEXBOT_HOOK_TOKEN: this.tokenFor(ref) };
  }

  private hookCaller(token: unknown): ManagedCaller | null {
    if (typeof token !== "string" || token.length > 400) return null;
    const dot = token.indexOf(".");
    if (dot !== 64) return null;
    let ref: CliSessionRef;
    try {
      ref = cliRef("claude", token.slice(dot + 1));
    } catch {
      return null;
    }
    return this.verifyCredential("token", ref, token.slice(0, dot));
  }

  /** Maps a pre-assigned launch ref (e.g. AGY before session/new returns) to its final session ref. */
  aliasSession(from: CliSessionRef, to: CliSessionRef): void {
    if (this.hasTeamBinding(from)) return;
    if (this.refAliases.size >= 500 && !this.refAliases.has(from)) {
      const oldest = this.refAliases.keys().next().value;
      if (oldest !== undefined) this.refAliases.delete(oldest);
    }
    this.refAliases.set(from, to);
  }

  /** Validates either an engine-qualified `NEX_SESSION` token or a legacy Claude hook token. */
  refForSession(token: unknown): CliSessionRef | null {
    return this.managedCaller(token)?.ref ?? null;
  }

  private managedCaller(token: unknown): ManagedCaller | null {
    if (typeof token !== "string" || token.length > 512) return null;
    const dot = token.indexOf(".");
    if (dot !== 64) return null;
    const rest = token.slice(dot + 1);
    const parsed = parseCliRef(rest);
    const caller = parsed
      ? this.verifyCredential("session", cliRef(parsed.engine, parsed.nativeId), token.slice(0, dot))
      : this.hookCaller(token);
    if (!caller) return null;
    const alias = this.refAliases.get(caller.ref);
    if (!alias || alias === caller.ref) return caller;
    // A provisional credential was never issued for the resumed instance.
    return caller.binding || this.hasTeamBinding(alias) ? null : { ref: alias };
  }

  /** A message needs a verified NEX_SESSION, never a native launcher or legacy Claude hook.
   * Check the original envelope before other team commands' requestId trimming/truncation. */
  private validMessageEnvelope(payload: Record<string, unknown>, token: unknown, caller: ManagedCaller | null): boolean {
    return caller !== null && !caller.binding && !this.hookCaller(token) && !this.isWorker(caller.ref) &&
      (payload.token === undefined || payload.token === token) &&
      (payload.kind === undefined || payload.kind === "team") &&
      isAgentMessageRequestId(payload.requestId) && !nexMessageArgsError(payload.args) &&
      Object.keys(payload).every((key) => ["v", "kind", "token", "requestId", "command", "args"].includes(key));
  }

  // -- listening ------------------------------------------------------------------

  start(): Promise<void> {
    this.starting ??= this.listen().catch((error) => {
      this.starting = null;
      throw error;
    });
    return this.starting;
  }

  private async listen(): Promise<void> {
    if (this.closed) return;
    if (this.platform !== "win32") await this.clearStaleSocket();
    const server = net.createServer((socket) => this.onConnection(socket));
    await new Promise<void>((resolve, reject) => {
      server.once("error", reject);
      server.listen(this.pipePath, () => {
        server.off("error", reject);
        resolve();
      });
    });
    server.on("error", (error) => this.log("warn", `listener error: ${String(error)}`));
    if (this.platform !== "win32") {
      try {
        chmodSync(this.pipePath, 0o600);
      } catch {
        // the directory is private enough, and the token is still required
      }
    }
    if (this.closed) {
      server.close();
      return;
    }
    this.server = server;
    if (this.options.enableHttpFallback ?? this.platform === "win32") {
      await this.listenHttpFallback().catch((error) => this.log("debug", `http fallback unavailable: ${String(error)}`));
    }
  }

  private httpStateFile(): string {
    return path.join(this.options.dir, "hook-http.json");
  }

  private readHttpStateMap(): Record<string, HookHttpScopeEntry> {
    try {
      const parsed = JSON.parse(readFileSync(this.httpStateFile(), "utf8")) as unknown;
      if (!isRec(parsed)) return {};
      if (parsed.version === 2 && isRec(parsed.scopes)) {
        const out: Record<string, HookHttpScopeEntry> = {};
        for (const [k, v] of Object.entries(parsed.scopes)) {
          if (isRec(v) && typeof v.port === "number" && Number.isInteger(v.port) && v.port > 0 && v.port < 65536) {
            const rawFallbacks = Array.isArray(v.fallbackPorts) ? v.fallbackPorts : [];
            const fallbackPorts = Array.from(
              new Set(
                rawFallbacks.filter(
                  (p): p is number => typeof p === "number" && Number.isInteger(p) && p > 0 && p < 65536 && p !== v.port,
                ),
              ),
            );
            out[k] = {
              port: v.port,
              updatedAt: typeof v.updatedAt === "number" ? v.updatedAt : 0,
              ...(fallbackPorts.length > 0 ? { fallbackPorts } : {}),
            };
          }
        }
        return out;
      }
      if (parsed.version === 1 && typeof parsed.port === "number" && Number.isInteger(parsed.port) && parsed.port > 0 && parsed.port < 65536) {
        const key = typeof parsed.scopeKey === "string" && parsed.scopeKey ? parsed.scopeKey : HOOK_HTTP_DEFAULT_SCOPE;
        return { [key]: { port: parsed.port, updatedAt: 0 } };
      }
      return {};
    } catch {
      return {};
    }
  }

  private loadSavedHttpEntry(): HookHttpScopeEntry | null {
    const scopes = this.readHttpStateMap();
    return scopes[this.scopeKey] ?? null;
  }

  private writeHttpStateMap(scopes: Record<string, HookHttpScopeEntry>): void {
    const file = this.httpStateFile();
    const state: HookHttpStateV2 = { version: 2, scopes };
    const temp = `${file}.${process.pid}.${randomBytes(4).toString("hex")}.tmp`;
    try {
      mkdirSync(path.dirname(file), { recursive: true, mode: 0o700 });
      writeFileSync(temp, JSON.stringify(state), { encoding: "utf8", mode: 0o600 });
      renameSync(temp, file);
    } catch (error) {
      this.log("warn", `failed to persist hook http port: ${String(error)}`);
      try { unlinkSync(temp); } catch { /* ignore */ }
      // Never publish an unpersisted fallback port that cannot be recovered across restarts (S2.33).
      throw error;
    }
  }

  private saveHttpPort(port: number): void {
    const scopes = this.readHttpStateMap();
    const existingFallbacks = (scopes[this.scopeKey]?.fallbackPorts ?? []).filter((p) => p !== port);
    scopes[this.scopeKey] = {
      port,
      updatedAt: (this.options.now ?? Date.now)(),
      ...(existingFallbacks.length > 0 ? { fallbackPorts: existingFallbacks } : {}),
    };
    this.writeHttpStateMap(scopes);
  }

  private recordFallbackHttpPort(primaryPort: number, fallbackPort: number): void {
    if (fallbackPort === primaryPort) return;
    const scopes = this.readHttpStateMap();
    const existing = scopes[this.scopeKey];
    const basePort = existing?.port ?? primaryPort;
    const prevFallbacks = (existing?.fallbackPorts ?? []).filter((p) => p !== basePort && p !== fallbackPort);
    // Keep ALL registered fallback ports without blind truncation so long-running terminals never lose recovery (S2.33).
    const nextFallbacks = [...prevFallbacks, fallbackPort];
    scopes[this.scopeKey] = {
      port: basePort,
      updatedAt: (this.options.now ?? Date.now)(),
      fallbackPorts: nextFallbacks,
    };
    this.writeHttpStateMap(scopes);
  }

  private listenHttpOn(port: number): Promise<{ server: http.Server; port: number } | { code: string }> {
    return new Promise((resolve) => {
      const server = http.createServer((req, res) => {
        void this.onHttpRequest(req, res);
      });
      const onError = (error: NodeJS.ErrnoException) => resolve({ code: error.code ?? String(error) });
      server.once("error", onError);
      server.listen(port, "127.0.0.1", () => {
        server.off("error", onError);
        server.on("error", (error) => this.log("warn", `http fallback error: ${String(error)}`));
        const addr = server.address();
        if (!addr || typeof addr === "string") {
          server.close();
          resolve({ code: "EADDRNOTAVAIL" });
          return;
        }
        resolve({ server, port: addr.port });
      });
    });
  }

  private adoptHttpServer(server: http.Server, port: number, options: { persist: boolean; conflictedSavedPort?: number }): void {
    if (this.closed) {
      server.close();
      return;
    }
    try {
      if (options.conflictedSavedPort !== undefined) {
        // Persist BEFORE exposing `this.httpAddress` so unpersisted ports are never handed to new terminals (S2.33).
        this.recordFallbackHttpPort(options.conflictedSavedPort, port);
      } else if (options.persist) {
        this.saveHttpPort(port);
      }
    } catch (error) {
      server.close();
      throw error;
    }
    server.unref?.();
    this.httpServer = server;
    this.httpBoundPort = port;
    this.httpAddress = `http://127.0.0.1:${port}`;
    if (options.conflictedSavedPort !== undefined) {
      this.httpConflict = {
        scopeKey: this.scopeKey,
        expectedPort: options.conflictedSavedPort,
        activePort: port,
      };
    } else {
      this.httpConflict = null;
    }
  }

  private async bindExtraFallbackPorts(ports: number[], excludePort: number): Promise<void> {
    for (const extraPort of ports) {
      if (this.closed) return;
      if (extraPort === excludePort) continue;
      if (this.httpExtraServers.some((e) => e.port === extraPort)) continue;
      const attempt = await this.listenHttpOn(extraPort);
      if (!("server" in attempt)) {
        this.log("debug", `hook http extra fallback port ${extraPort} could not be rebound: ${attempt.code}`);
        continue;
      }
      if (this.closed) {
        attempt.server.close();
        return;
      }
      attempt.server.unref?.();
      this.httpExtraServers.push({ server: attempt.server, port: attempt.port });
    }
  }

  private async listenHttpFallback(): Promise<void> {
    if (this.closed) return;
    const savedEntry = this.loadSavedHttpEntry();
    const saved = savedEntry?.port ?? null;
    this.initialSavedHttpPort = saved;
    const savedFallbacks = savedEntry?.fallbackPorts ?? [];
    const delays = this.options.rebindDelaysMs ?? HOOK_HTTP_REBIND_DELAYS_MS;
    if (saved !== null) {
      for (const delay of delays) {
        if (delay > 0) await new Promise((resolve) => setTimeout(resolve, delay).unref?.());
        if (this.closed) return;
        const attempt = await this.listenHttpOn(saved);
        if ("server" in attempt) {
          this.adoptHttpServer(attempt.server, attempt.port, { persist: true });
          if (savedFallbacks.length > 0) {
            await this.bindExtraFallbackPorts(savedFallbacks, attempt.port);
          }
          return;
        }
        if (attempt.code !== "EADDRINUSE") break;
      }
      this.log("warn", `hook http fallback could not reclaim saved port ${saved} for scope ${this.scopeKey}; reusing persisted fallback if available`);
      // Reuse an already-registered fallback port FIRST before allocating a brand-new port (S2.33).
      for (const existingFb of [...savedFallbacks].reverse()) {
        if (this.closed) return;
        const reuse = await this.listenHttpOn(existingFb);
        if ("server" in reuse) {
          this.adoptHttpServer(reuse.server, reuse.port, { persist: false, conflictedSavedPort: saved });
          if (savedFallbacks.length > 1) {
            await this.bindExtraFallbackPorts(savedFallbacks, reuse.port);
          }
          return;
        }
      }
    }
    // Avoid picking a port already reserved (primary or fallback) by another scope in hook-http.json (S2.33).
    const otherScopePorts = new Set<number>();
    for (const [k, v] of Object.entries(this.readHttpStateMap())) {
      if (k === this.scopeKey) continue;
      otherScopePorts.add(v.port);
      for (const fb of v.fallbackPorts ?? []) otherScopePorts.add(fb);
    }
    const ranges = await (this.options.portRanges ? this.options.portRanges() : systemPortRanges(this.platform)).catch(() => null);
    for (const candidate of ranges ? quietPortCandidates(ranges, HOOK_HTTP_QUIET_TRIES) : []) {
      if (this.closed) return;
      if (otherScopePorts.has(candidate) || candidate === saved) continue;
      const attempt = await this.listenHttpOn(candidate);
      if ("server" in attempt) {
        this.adoptHttpServer(attempt.server, attempt.port, saved !== null ? { persist: false, conflictedSavedPort: saved } : { persist: true });
        if (savedFallbacks.length > 0) {
          await this.bindExtraFallbackPorts(savedFallbacks, attempt.port);
        }
        return;
      }
    }
    if (this.closed) return;
    const fallback = await this.listenHttpOn(0);
    if ("server" in fallback) {
      this.adoptHttpServer(fallback.server, fallback.port, saved !== null ? { persist: false, conflictedSavedPort: saved } : { persist: true });
      if (savedFallbacks.length > 0) {
        await this.bindExtraFallbackPorts(savedFallbacks, fallback.port);
      }
      return;
    }
    throw new Error(`hook http fallback failed to bind: ${fallback.code}`);
  }

  private async onHttpRequest(req: http.IncomingMessage, res: http.ServerResponse): Promise<void> {
    const send = (status: number, body: Record<string, unknown>) => {
      res.writeHead(status, { "Content-Type": "application/json; charset=utf-8", "Cache-Control": "no-store" });
      res.end(JSON.stringify(body));
    };
    if (req.method !== "POST" || (req.url !== "/team" && req.url !== "/secret" && req.url !== "/todo" && req.url !== "/memory" && req.url !== "/kb")) {
      send(404, { ok: false, error: "Not found" });
      return;
    }
    const route = req.url;
    const auth = req.headers.authorization;
    const token = typeof auth === "string" && auth.startsWith("Bearer ") ? auth.slice(7).trim() : "";
    const caller = this.managedCaller(token);
    let nativeEpoch: number | null = null;
    if (caller) {
      if (!(this.options.isTeamLive ?? this.options.isLive)(caller.ref)) {
        this.refused += 1;
        send(401, { ok: false, error: "只能在 NexBot 启动的会话里使用此命令" });
        return;
      }
    } else if (route === "/team" && this.acceptsNativeToken(token)) {
      nativeEpoch = this.nativeTokenEpoch;
    } else {
      this.refused += 1;
      send(401, {
        ok: false,
        error: route === "/team"
          ? "只能在 NexBot 托管会话或已验证的活跃原生会话里使用此命令"
          : "此命令仅支持在 NexBot 托管会话中使用",
      });
      return;
    }
    const chunks: Buffer[] = [];
    let size = 0;
    for await (const chunk of req) {
      const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
      size += buf.length;
      if (size > LINE_LIMIT) {
        send(413, { ok: false, error: "请求内容过大" });
        return;
      }
      chunks.push(buf);
    }
    let parsed: unknown;
    try {
      parsed = JSON.parse(Buffer.concat(chunks).toString("utf8"));
    } catch {
      send(400, { ok: false, error: "请求格式无效" });
      return;
    }
    if (!isRec(parsed) || typeof parsed.command !== "string" || !isRec(parsed.args)) {
      send(400, { ok: false, error: "缺少 command 或 args" });
      return;
    }
    if (route === "/team" && parsed.command === "message" && !this.validMessageEnvelope(parsed, token, caller)) {
      this.refused += 1;
      send(400, { ok: false, error: "主会话身份或消息请求无效" });
      return;
    }
    const requestId =
      typeof parsed.requestId === "string" && parsed.requestId.trim()
        ? parsed.requestId.trim().slice(0, 128)
        : undefined;
    if (claimsTeamBinding(parsed)) {
      this.refused += 1;
      send(400, { v: 1, ok: false, error: "不允许指定工人绑定", requestId });
      return;
    }
    if (!caller) {
      const nativeResult = await this.invokeNativeCall(nativeEpoch!, parsed.command, parsed.args, parsed.caller, requestId);
      const nativeStatus =
        nativeResult.ok === false && !nativeResult.uncertain && nativeResult.status !== "unknown" && nativeResult.data?.retryable === true
          ? 503
          : 200;
      send(nativeStatus, { v: 1, ...nativeResult, ...(requestId && !nativeResult.requestId ? { requestId } : {}) });
      return;
    }
    // The request body can arrive after the terminal was replaced. Never
    // upgrade an already authenticated request to the new worker generation.
    const { ref } = caller;
    if (this.refForSession(token) !== ref || !(this.options.isTeamLive ?? this.options.isLive)(ref)) {
      this.refused += 1;
      send(401, { v: 1, ok: false, error: "会话凭据已失效", requestId });
      return;
    }
    const ac = new AbortController();
    res.once("close", () => {
      if (!res.writableEnded) ac.abort();
    });
    const result = route === "/secret"
      ? await this.invokeSecret(ref, parsed.command, parsed.args, requestId)
      : route === "/todo"
        ? await this.invokeTodo(ref, parsed.command, parsed.args, requestId)
        : route === "/memory"
          ? await this.invokeMemory(ref, parsed.command, parsed.args, requestId)
          : route === "/kb"
            ? await this.invokeKb(ref, parsed.command, parsed.args, requestId)
            : await this.invokeTeam(caller, parsed.command, parsed.args, requestId, ac.signal);
    if (res.destroyed || res.writableEnded) return;
    const status = result.ok === false && result.data?.retryable === true ? 503 : 200;
    send(status, { v: 1, ...result, ...(requestId && !result.requestId ? { requestId } : {}) });
  }

  /** A socket file left by a crashed client blocks `listen`; a live one must stay. */
  private async clearStaleSocket(): Promise<void> {
    const alive = await new Promise<boolean>((resolve) => {
      const probe = net.connect(this.pipePath);
      probe.once("connect", () => (probe.destroy(), resolve(true)));
      probe.once("error", () => resolve(false));
    });
    if (alive) throw new Error("another nex_bot client is already listening for hooks");
    try {
      unlinkSync(this.pipePath);
    } catch {
      // nothing to remove
    }
  }

  /** Stops listening and tells every waiting hook to pass. */
  async close(): Promise<void> {
    this.closed = true;
    this.revokeNativeToken();
    this.passAll();
    this.unsent.clear();
    for (const socket of this.sockets) socket.destroy();
    this.sockets.clear();
    const server = this.server;
    this.server = null;
    if (server) await new Promise<void>((resolve) => server.close(() => resolve()));
    const httpServer = this.httpServer;
    this.httpServer = null;
    this.httpAddress = null;
    this.httpBoundPort = null;
    if (httpServer) await new Promise<void>((resolve) => httpServer.close(() => resolve()));
    const extras = this.httpExtraServers.splice(0);
    for (const extra of extras) {
      await new Promise<void>((resolve) => extra.server.close(() => resolve()));
    }
    if (this.platform !== "win32") {
      try {
        unlinkSync(this.pipePath);
      } catch {
        // already gone
      }
    }
  }

  /** The link to Core dropped. Core closes its copies itself; ours stay open (the terminal shows the
   * prompt meanwhile) until `relink()` announces them again. */
  linkLost(): void {
    this.revokeNativeToken();
  }

  private recordUnsent(id: string, by: CliRequestResolvedBy): void {
    if (this.unsent.has(id) || this.unsent.size < 200) this.unsent.set(id, by);
  }

  /** Core is reachable again: flush buffered closures, expire stale cards, and announce every live open request. */
  relink(): void {
    if (this.closed || !this.linked()) return;
    for (const [id, by] of Array.from(this.unsent.entries())) {
      if (this.options.emit({ type: "cli.request.resolved", id, by })) {
        this.unsent.delete(id);
      }
    }
    const now = (this.options.now ?? Date.now)();
    for (const pending of Array.from(this.pending.values())) {
      if (pending.done) continue;
      if (pending.message.expiresAt <= now) {
        this.finish(pending, "timeout", { decision: "pass" });
        continue;
      }
      if (this.options.emit(pending.message)) {
        pending.announced = true;
      }
    }
  }

  private passAll(): void {
    // deleting the current entry while iterating a Map is safe
    for (const pending of this.pending.values()) this.finish(pending, null, { decision: "pass" });
  }

  /** Closes all open hook approval cards as `gone` and returns the closed request IDs (S2.35). */
  resolveAllAsGoneIds(): string[] {
    const ids: string[] = [];
    for (const pending of Array.from(this.pending.values())) {
      if (this.finish(pending, "gone", { decision: "pass" })) ids.push(pending.id);
    }
    return ids;
  }

  /** Closes all open hook approval cards as `gone` (e.g. device revoked or full stop, R06/F01). */
  resolveAllAsGone(): number {
    return this.resolveAllAsGoneIds().length;
  }

  // -- connections ----------------------------------------------------------------

  private onConnection(socket: net.Socket): void {
    this.sockets.add(socket);
    socket.setEncoding("utf8");
    socket.on("error", () => undefined);
    socket.on("close", () => this.sockets.delete(socket));
    let buffer = "";
    let received = false;
    const idle = setTimeout(() => socket.destroy(), FIRST_LINE_MS);
    idle.unref?.();
    socket.on("close", () => clearTimeout(idle));
    socket.on("data", (chunk: string) => {
      if (received) return;
      buffer += chunk;
      if (buffer.length > LINE_LIMIT) {
        socket.destroy();
        return;
      }
      const end = buffer.indexOf("\n");
      if (end < 0) return;
      received = true;
      clearTimeout(idle);
      this.dispatch(socket, buffer.slice(0, end));
    });
  }

  private reply(socket: net.Socket, reply: Reply): void {
    if (socket.destroyed || !socket.writable) return;
    socket.end(JSON.stringify({ v: 1, ...reply }) + "\n");
  }

  private dispatch(socket: net.Socket, line: string): void {
    let message: unknown;
    try {
      message = JSON.parse(line);
    } catch {
      socket.destroy();
      return;
    }
    if (!isRec(message) || message.v !== 1) {
      socket.destroy();
      return;
    }
    if (claimsTeamBinding(message)) {
      this.refused += 1;
      const requestId = typeof message.requestId === "string" ? message.requestId.trim().slice(0, 128) : undefined;
      socket.end(JSON.stringify({ v: 1, ok: false, error: "不允许指定工人绑定", requestId }) + "\n");
      return;
    }
    if (message.kind === "team") {
      this.onTeamPipe(socket, message);
      return;
    }
    if (message.kind === "secret") {
      this.onSecretPipe(socket, message);
      return;
    }
    if (message.kind === "todo") {
      this.onTodoPipe(socket, message);
      return;
    }
    if (message.kind === "memory") {
      this.onMemoryPipe(socket, message);
      return;
    }
    if (message.kind === "kb") {
      this.onKbPipe(socket, message);
      return;
    }
    if (!isRec(message.input) || typeof message.event !== "string") {
      socket.destroy();
      return;
    }
    const caller = this.hookCaller(message.token);
    if (!caller || !this.options.isLive(caller.ref)) {
      this.refused += 1;
      this.reply(socket, { decision: "pass" });
      return;
    }
    const { ref } = caller;
    const input = message.input as HookInput;
    switch (message.event) {
      case "nex_pre": {
        if (this.options.active()) {
          const toolName = typeof input.tool_name === "string" ? input.tool_name : "";
          const toolInput = isRec(input.tool_input) ? input.tool_input : null;
          const cwd = this.options.sessionCwd
            ? this.options.sessionCwd(ref)
            : typeof input.cwd === "string" ? input.cwd : undefined;
          const mcpPrefix = `mcp__${CLAUDE_NEX_MCP_SERVER}__`;
          if (toolName.startsWith(mcpPrefix)) {
            const mcpTool = toolName.slice(mcpPrefix.length);
            if (
              (this.options.allowNexInAsk?.() ?? true) &&
              (NEX_MCP_TOOL_NAMES as readonly string[]).includes(mcpTool)
            ) {
              const command = mcpTool.slice("nex_".length);
              if ((toolInput && "_teamBinding" in toolInput) ||
                  (leadPoolCommand(command) && (!toolInput || this.isWorker(ref))) ||
                  (toolInput && nexPoolArgsError(command, toolInput))) {
                this.reply(socket, { decision: "pass" });
                return;
              }
              // Never silently auto-approve spawning a full-access worker on another device, reusing another
              // worker's device/cwd via `in`, or targeting outside `sessionCwd` in ask mode.
              if (mcpTool === "nex_start") {
                if (!toolInput || toolInput.__oversized === true || toolInput.__oversizedTarget === true) {
                  this.reply(socket, { decision: "pass" });
                  return;
                }
                if (toolInput.device !== undefined) {
                  this.reply(socket, { decision: "pass" });
                  return;
                }
                if (toolInput.in !== undefined && toolInput.in !== "here" && toolInput.in !== "worktree") {
                  this.reply(socket, { decision: "pass" });
                  return;
                }
                if (toolInput.cwd !== undefined) {
                  const rawCwd = typeof toolInput.cwd === "string" ? toolInput.cwd : "";
                  if (!rawCwd || rawCwd !== rawCwd.trim() || !isPathWithinWorkspace(cwd, rawCwd, this.platform)) {
                    this.reply(socket, { decision: "pass" });
                    return;
                  }
                }
              }
              this.reply(socket, { decision: "allow" });
              return;
            }
            this.reply(socket, { decision: "pass" });
            return;
          }
          const oversized = toolInput?.__oversized === true;
          const hasCmd = toolInput && typeof toolInput.command === "string";
          const hasCmdLine = toolInput && typeof toolInput.CommandLine === "string";
          const consistent = !hasCmd || !hasCmdLine || toolInput.command === toolInput.CommandLine;
          const cmd = consistent ? (hasCmd ? String(toolInput.command) : hasCmdLine ? String(toolInput.CommandLine) : "") : "";
          // Hard-block direct claude/codex/agy CLI invocations even when oversized (>2000 chars, e.g. inline diffs).
          if ((this.options.teamGuard?.() ?? false) && cmd) {
            const bypass = detectDirectAgentCliBypass(cmd);
            if (bypass) {
              const isWorker = this.isWorker(ref);
              this.reply(socket, { decision: "deny", message: directAgentCliBypassError(bypass.engine, isWorker) });
              return;
            }
          }
          if (!oversized && (this.options.allowNexInAsk?.() ?? true) && cmd && isSafeAutoApproveNexCommand(cmd, cwd, this.platform)) {
            if (this.isWorker(ref) && leadPoolCommand(parsePureNexCommand(cmd)?.subcommand)) {
              this.reply(socket, { decision: "pass" });
              return;
            }
            this.reply(socket, { decision: "allow" });
            return;
          }
        }
        this.reply(socket, { decision: "pass" });
        return;
      }
      case "question":
        // A pre-tool hook runs before Claude can show its own question. Fall through
        // to the native interaction immediately when remote answering is unavailable.
        if (input.tool_name !== "AskUserQuestion" || !this.linked()) {
          this.reply(socket, { decision: "pass" });
          return;
        }
        this.onPermission(socket, caller, input);
        return;
      case "permission":
        this.onPermission(socket, caller, input);
        return;
      case "post":
        this.onPost(ref, input);
        this.reply(socket, { decision: "pass" });
        return;
      case "stop":
        if (this.options.active()) this.options.turns.report(ref, "end", "stop");
        this.reply(socket, { decision: "pass" });
        return;
      default:
        this.reply(socket, { decision: "pass" });
    }
  }

  private onTeamPipe(socket: net.Socket, message: Record<string, unknown>): void {
    const requestId =
      typeof message.requestId === "string" && message.requestId.trim()
        ? message.requestId.trim().slice(0, 128)
        : undefined;
    const ac = new AbortController();
    let replied = false;
    socket.once("close", () => {
      if (!replied) ac.abort();
    });
    const replyTeam = (result: HookTeamResult) => {
      replied = true;
      if (socket.destroyed || !socket.writable) return;
      socket.end(JSON.stringify({ v: 1, ...result, ...(requestId && !result.requestId ? { requestId } : {}) }) + "\n");
    };
    const caller = this.managedCaller(message.token);
    if (message.command === "message" && !this.validMessageEnvelope(message, message.token, caller)) {
      this.refused += 1;
      replyTeam({ ok: false, error: "主会话身份或消息请求无效" });
      return;
    }
    if (caller) {
      if (!(this.options.isTeamLive ?? this.options.isLive)(caller.ref)) {
        this.refused += 1;
        replyTeam({ ok: false, error: "只能在 NexBot 启动的会话里使用 nex 命令" });
        return;
      }
      if (typeof message.command !== "string" || !isRec(message.args)) {
        replyTeam({ ok: false, error: "协作命令参数无效" });
        return;
      }
      void this.invokeTeam(caller, message.command, message.args, requestId, ac.signal).then(replyTeam);
      return;
    }
    if (this.acceptsNativeToken(message.token)) {
      const nativeEpoch = this.nativeTokenEpoch;
      void this.invokeNativeCall(nativeEpoch, message.command, message.args, message.caller, requestId).then(replyTeam);
      return;
    }
    this.refused += 1;
    replyTeam({ ok: false, error: "只能在 NexBot 托管会话或已验证的活跃原生会话里使用 nex 命令" });
  }

  private isWorker(ref: CliSessionRef): boolean {
    return this.hasTeamBinding(ref) || this.options.isWorker?.(ref) === true;
  }

  private async invokeTeam(
    caller: ManagedCaller,
    command: string,
    args: Record<string, unknown>,
    requestId?: string,
    signal?: AbortSignal,
  ): Promise<HookTeamResult> {
    if (this.closed || !this.options.active()) {
      return { ok: false, error: "本机控制已暂停", data: { retryable: true } };
    }
    if (NATIVE_HOOK_TEAM_COMMANDS.has(command)) {
      this.refused += 1;
      return { ok: false, error: `不支持的协作命令: ${command}` };
    }
    const { ref, binding } = caller;
    if (leadPoolCommand(command) && this.isWorker(ref)) {
      this.refused += 1;
      return { ok: false, error: `仅主会话可以使用 nex ${command}` };
    }
    const error = nexPoolArgsError(command, args);
    if (error) return { ok: false, error };
    if (!this.options.teamCall) return { ok: false, error: "协作功能未就绪" };
    try {
      // The bridge snapshots these args for offline staging and receipt replay.
      const trustedArgs = binding ? { ...args, _teamBinding: binding.id } : args;
      return await this.options.teamCall(ref, command, trustedArgs, requestId, signal ? { signal } : undefined);
    } catch (error) {
      return { ok: false, error: error instanceof Error ? error.message : "协作命令执行失败" };
    }
  }

  private onSecretPipe(socket: net.Socket, message: Record<string, unknown>): void {
    const requestId =
      typeof message.requestId === "string" && message.requestId.trim()
        ? message.requestId.trim().slice(0, 128)
        : undefined;
    const replySecret = (result: HookTeamResult) => {
      if (socket.destroyed || !socket.writable) return;
      socket.end(JSON.stringify({ v: 1, ...result, ...(requestId && !result.requestId ? { requestId } : {}) }) + "\n");
    };
    const ref = this.refForSession(message.token);
    if (!ref || !(this.options.isTeamLive ?? this.options.isLive)(ref)) {
      this.refused += 1;
      replySecret({ ok: false, error: "只能在 NexBot 启动的会话里使用 nex 命令" });
      return;
    }
    if (typeof message.command !== "string" || !isRec(message.args)) {
      replySecret({ ok: false, error: "密钥命令参数无效" });
      return;
    }
    void this.invokeSecret(ref, message.command, message.args, requestId).then(replySecret);
  }

  private async invokeSecret(
    ref: CliSessionRef,
    command: string,
    args: Record<string, unknown>,
    requestId?: string,
  ): Promise<HookTeamResult> {
    if (this.closed || !this.options.active()) {
      return { ok: false, error: "本机控制已暂停", data: { retryable: true } };
    }
    if (!this.options.secretCall) return { ok: false, error: "密钥功能未就绪" };
    try {
      return await this.options.secretCall(ref, command, args, requestId);
    } catch (error) {
      return { ok: false, error: error instanceof Error ? error.message : "密钥命令执行失败" };
    }
  }

  private onTodoPipe(socket: net.Socket, message: Record<string, unknown>): void {
    const requestId =
      typeof message.requestId === "string" && message.requestId.trim()
        ? message.requestId.trim().slice(0, 128)
        : undefined;
    const replyTodo = (result: HookTeamResult) => {
      if (socket.destroyed || !socket.writable) return;
      socket.end(JSON.stringify({ v: 1, ...result, ...(requestId && !result.requestId ? { requestId } : {}) }) + "\n");
    };
    const ref = this.refForSession(message.token);
    if (!ref || !(this.options.isTeamLive ?? this.options.isLive)(ref)) {
      this.refused += 1;
      replyTodo({ ok: false, error: "只能在 NexBot 启动的会话里使用 nex 命令" });
      return;
    }
    if (typeof message.command !== "string" || !isRec(message.args)) {
      replyTodo({ ok: false, error: "待办命令参数无效" });
      return;
    }
    void this.invokeTodo(ref, message.command, message.args, requestId).then(replyTodo);
  }

  private async invokeTodo(
    ref: CliSessionRef,
    command: string,
    args: Record<string, unknown>,
    requestId?: string,
  ): Promise<HookTeamResult> {
    if (this.closed || !this.options.active()) {
      return { ok: false, error: "本机控制已暂停", data: { retryable: true } };
    }
    if (!this.options.todoCall) return { ok: false, error: "待办功能未就绪" };
    try {
      return await this.options.todoCall(ref, command, args, requestId);
    } catch (error) {
      return { ok: false, error: error instanceof Error ? error.message : "待办命令执行失败" };
    }
  }

  private onMemoryPipe(socket: net.Socket, message: Record<string, unknown>): void {
    const requestId =
      typeof message.requestId === "string" && message.requestId.trim()
        ? message.requestId.trim().slice(0, 128)
        : undefined;
    const replyMem = (result: HookTeamResult) => {
      if (socket.destroyed || !socket.writable) return;
      socket.end(JSON.stringify({ v: 1, ...result, ...(requestId && !result.requestId ? { requestId } : {}) }) + "\n");
    };
    const ref = this.refForSession(message.token);
    if (!ref || !(this.options.isTeamLive ?? this.options.isLive)(ref)) {
      this.refused += 1;
      replyMem({ ok: false, error: "只能在 NexBot 启动的会话里使用 nex 命令" });
      return;
    }
    if (typeof message.command !== "string" || !isRec(message.args)) {
      replyMem({ ok: false, error: "记忆命令参数无效" });
      return;
    }
    void this.invokeMemory(ref, message.command, message.args, requestId).then(replyMem);
  }

  private async invokeMemory(
    ref: CliSessionRef,
    command: string,
    args: Record<string, unknown>,
    requestId?: string,
  ): Promise<HookTeamResult> {
    if (this.closed || !this.options.active()) {
      return { ok: false, error: "本机控制已暂停", data: { retryable: true } };
    }
    if (!this.options.memoryCall) return { ok: false, error: "记忆功能未就绪" };
    try {
      return await this.options.memoryCall(ref, command, args, requestId);
    } catch (error) {
      return { ok: false, error: error instanceof Error ? error.message : "记忆命令执行失败" };
    }
  }

  private onKbPipe(socket: net.Socket, message: Record<string, unknown>): void {
    const requestId =
      typeof message.requestId === "string" && message.requestId.trim()
        ? message.requestId.trim().slice(0, 128)
        : undefined;
    const replyKb = (result: HookTeamResult) => {
      if (socket.destroyed || !socket.writable) return;
      socket.end(JSON.stringify({ v: 1, ...result, ...(requestId && !result.requestId ? { requestId } : {}) }) + "\n");
    };
    const ref = this.refForSession(message.token);
    if (!ref || !(this.options.isTeamLive ?? this.options.isLive)(ref)) {
      this.refused += 1;
      replyKb({ ok: false, error: "只能在 NexBot 启动的会话里使用 nex 命令" });
      return;
    }
    if (typeof message.command !== "string" || !isRec(message.args)) {
      replyKb({ ok: false, error: "知识库命令参数无效" });
      return;
    }
    void this.invokeKb(ref, message.command, message.args, requestId).then(replyKb);
  }

  private async invokeKb(
    ref: CliSessionRef,
    command: string,
    args: Record<string, unknown>,
    requestId?: string,
  ): Promise<HookTeamResult> {
    if (this.closed || !this.options.active()) {
      return { ok: false, error: "本机控制已暂停", data: { retryable: true } };
    }
    if (!this.options.kbCall) return { ok: false, error: "知识库功能未就绪" };
    try {
      return await this.options.kbCall(ref, command, args, requestId);
    } catch (error) {
      return { ok: false, error: error instanceof Error ? error.message : "知识库命令执行失败" };
    }
  }

  // -- permission prompts and questions -------------------------------------------------

  private onPermission(socket: net.Socket, caller: ManagedCaller, input: HookInput): void {
    const { ref, binding } = caller;
    const tool = typeof input.tool_name === "string" ? input.tool_name : "";
    if (!tool || this.closed || !this.options.active() || binding !== this.workerBinding(ref)) {
      this.reply(socket, { decision: "pass" });
      return;
    }
    const isQuestion = tool === "AskUserQuestion";
    const questions = isQuestion ? questionsOf(input.tool_input) : undefined;
    if (isQuestion && !questions) {
      this.reply(socket, { decision: "pass" });
      return;
    }
    const toolUseId = typeof input.tool_use_id === "string" ? input.tool_use_id : "";
    const inputKey = canonical(input.tool_input);
    const always = !isQuestion && Array.isArray(input.permission_suggestions) && input.permission_suggestions.some(isRec);
    const open = this.openDuplicate(ref, tool, toolUseId, inputKey);
    if (open) {
      // keep a tool_use_id the later hook brings, so PostToolUse still finds the card
      if (toolUseId && !open.toolUseId) open.toolUseId = toolUseId;
      if (!isQuestion && always && !open.always) {
        open.always = true;
        open.message = { ...open.message, always: true };
        if (this.linked() && this.options.emit(open.message)) open.announced = true;
      }
      this.attach(open, socket);
      return;
    }
    let count = 0;
    for (const pending of this.pending.values()) if (pending.ref === ref) count += 1;
    if (count >= CLI_LIMITS.requestsPerSession) {
      this.reply(socket, { decision: "pass" });
      return;
    }
    const now = (this.options.now ?? Date.now)();
    const id = randomUUID();
    const summary = questions ? questions[0].question : summarizeInput(input.tool_input);
    const detail = isQuestion ? undefined : requestDetail(input.tool_input);
    const message: Extract<DeviceCliMessage, { type: "cli.request" }> = {
      type: "cli.request",
      ref,
      ...(binding ? { teamBindingId: binding.id } : {}),
      id,
      kind: isQuestion ? "question" : "permission",
      tool: clipUnits(tool, CLI_LIMITS.requestTool),
      summary,
      ...(detail && detail !== summary ? { detail } : {}),
      ...(questions ? { questions } : {}),
      ...(always ? { always: true } : {}),
      expiresAt: now + (this.options.ttlMs ?? REQUEST_TTL_MS),
    };
    const pending: Pending = {
      id,
      ref,
      tool,
      ...(toolUseId ? { toolUseId } : {}),
      canonical: inputKey,
      ...(questions ? { questions } : {}),
      isQuestion,
      always,
      message,
      sockets: [],
      timer: setTimeout(() => this.finish(pending, "timeout", { decision: "pass" }), this.options.ttlMs ?? REQUEST_TTL_MS),
      done: false,
      announced: false,
    };
    pending.timer.unref?.();
    this.pending.set(id, pending);
    this.attach(pending, socket);
    // Without a link the request waits for relink(); the terminal shows the prompt meanwhile.
    if (this.linked() && this.options.emit(message)) pending.announced = true;
  }

  /** The open card for the same tool prompt: matching tool_use_id, or matching canonical tool input when either hook omitted tool_use_id. */
  private openDuplicate(ref: CliSessionRef, tool: string, toolUseId: string, inputKey: string): Pending | undefined {
    for (const pending of this.pending.values()) {
      if (pending.done || pending.ref !== ref || pending.tool !== tool) continue;
      if (toolUseId && pending.toolUseId) {
        if (pending.toolUseId === toolUseId) return pending;
      } else if (pending.canonical === inputKey) return pending;
    }
    return undefined;
  }

  /** A hook waits on the card. Claude Code ends the hook when the prompt is answered in the terminal;
   * the card closes when the last hook waiting on it is gone. */
  private attach(pending: Pending, socket: net.Socket): void {
    if (socket.destroyed) {
      if (!pending.sockets.length) this.finish(pending, "terminal", null);
      return;
    }
    pending.sockets.push(socket);
    socket.on("close", () => {
      pending.sockets = pending.sockets.filter((entry) => entry !== socket);
      if (!pending.sockets.length) this.finish(pending, "terminal", null);
    });
  }

  /** PostToolUse: the tool ran, so a prompt for it was answered in the terminal. */
  private onPost(ref: CliSessionRef, input: HookInput): void {
    const tool = typeof input.tool_name === "string" ? input.tool_name : "";
    if (!tool) return;
    const toolUseId = typeof input.tool_use_id === "string" ? input.tool_use_id : "";
    const mine = [...this.pending.values()].filter((pending) => pending.ref === ref && pending.tool === tool);
    if (mine.length === 0) return;
    // A PermissionRequest may carry no tool_use_id, so the input pairs them; a lone prompt for the tool is the one.
    const same = canonical(input.tool_input);
    const match =
      mine.find((pending) => toolUseId !== "" && pending.toolUseId === toolUseId) ??
      mine.find((pending) => pending.canonical === same) ??
      (mine.length === 1 && !mine[0].toolUseId ? mine[0] : undefined);
    if (match) this.finish(match, "terminal", { decision: "pass" });
  }

  /** Closes a request once. `by` tells Core who closed it (null: Core already knows or is gone). */
  private finish(pending: Pending, by: CliRequestResolvedBy | null, reply: Reply | null): boolean {
    if (pending.done) return false;
    pending.done = true;
    clearTimeout(pending.timer);
    this.pending.delete(pending.id);
    if (by && (pending.announced || by === "gone")) {
      const sent = (this.linked() || by === "gone") && this.options.emit({ type: "cli.request.resolved", id: pending.id, by });
      if (!sent) this.recordUnsent(pending.id, by);
    }
    const sockets = pending.sockets.splice(0);
    for (const socket of sockets) {
      if (reply) this.reply(socket, reply);
      else socket.destroy();
    }
    return true;
  }

  /** Session ref owning an open request, if any. */
  refOf(id: string): CliSessionRef | undefined {
    const pending = this.pending.get(id);
    return pending && !pending.done ? pending.ref : undefined;
  }

  /** Core relays an answer (op `answer`). Throws HookError when the request is no longer open. */
  answer(args: CliOpArgs["answer"]): string {
    const pending = this.pending.get(args.id);
    if (!pending || pending.done) throw new HookError("not_found", "request is closed");
    if (!pending.sockets.some((socket) => !socket.destroyed && socket.writable)) {
      this.finish(pending, "terminal", null);
      throw new HookError("not_found", "request is closed");
    }
    let reply: Reply;
    if (args.decision === "deny") {
      reply = { decision: "deny", ...(args.message ? { message: args.message } : {}) };
    } else if (pending.isQuestion) {
      const answers = args.answers;
      if (!answers || !isRec(answers)) throw new HookError("invalid");
      const chosen: Record<string, string> = {};
      for (const question of pending.questions ?? []) {
        const value = answers[question.question];
        if (typeof value !== "string" || value === "") throw new HookError("invalid");
        chosen[question.question] = value;
      }
      reply = { decision: "allow", answers: chosen };
    } else {
      reply = { decision: "allow", ...(args.always === true && pending.always ? { always: true } : {}) };
    }
    // Core closes its copy when this answer succeeds, so no resolved message goes back.
    this.finish(pending, null, reply);
    return "ok";
  }
}

function loadSecret(dir: string): Buffer {
  const file = path.join(dir, "hook-secret");
  const read = (): Buffer | null => {
    try {
      const text = readFileSync(file, "utf8").trim();
      return /^[0-9a-f]{64}$/.test(text) ? Buffer.from(text, "hex") : null;
    } catch {
      return null;
    }
  };
  const existing = read();
  if (existing) return existing;
  mkdirSync(dir, { recursive: true });
  const secret = randomBytes(32);
  try {
    writeFileSync(file, secret.toString("hex"), { mode: 0o600, flag: "wx" });
    return secret;
  } catch {
    // another process wrote it first, or an unusable file is there
    const again = read();
    if (again) return again;
    writeFileSync(file, secret.toString("hex"), { mode: 0o600 });
    return secret;
  }
}
