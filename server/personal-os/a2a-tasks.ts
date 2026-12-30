import { canonical, hash, id, now, type CoreStore, type Row } from "./store.ts";
import { openDispatchForTeamRun, teamDispatchLink } from "./cli-agents/team-links.ts";
import { reviewFor } from "./cli-agents/team-review.ts";
import { BOT_TEAM_LEAD_ROLE } from "../../shared/bot-collaboration.ts";
import {
  isCliEngine,
  parseCliKey,
  type CliEngine,
  type CliPermissionMode,
} from "../../shared/cli-agents.ts";
import {
  A2A_LIMITS,
  A2A_PROTOCOL_VERSION,
  A2AProtocolError,
  agentIdentityKey,
  canTransitionA2ATaskStatus,
  checkA2APermissionCompatibility,
  deriveRoleCapabilities,
  detectA2ADelegationCycle,
  isTerminalA2ATaskStatus,
  isValidEventStatusPair,
  parseA2ATaskEnvelope,
  parseA2ATaskEvent,
  parseA2ATaskHandoffRequest,
  sameAgentRef,
  type A2AAgentRef,
  type A2AContextSummaryRef,
  type A2APermissionMode,
  type A2APermissionScope,
  type A2ATaskEnvelope,
  type A2ATaskEvent,
  type A2ATaskEventKind,
  type A2ATaskHandoffRequest,
  type A2ATaskStatus,
  type A2AWorkspaceRef,
} from "../../shared/a2a-task.ts";

const A2A_AUDIT_ENTITY = "a2a_task";
const A2A_AUDIT_EVENT_ACTION = "a2a.task.event";
const A2A_AUDIT_STATE_ACTION = "a2a.task.state";
const A2A_HANDOFF_COMMAND = "a2a.handoff";
const A2A_EVENT_COMMAND = "a2a.event";
const A2A_TRANSITION_COMMAND = "a2a.transition";
const A2A_DELEGATE_COMMAND = "a2a.delegate";

const DEFAULT_TASK_ROLE = "执行";
const DEFAULT_WORKER_ROLE = "实现";
const WRITE_TOOLS = new Set([
  "memory.write",
  "memory.delete",
  "memory.forget",
  "device.exec",
  "device.computer",
  "cli.start",
  "cli.send",
  "cli.review",
  "cli.approve",
  "skill.create",
  "skill.update",
  "skill.delete",
  "todo.save",
  "todo.delete",
  "routine.save",
  "routine.delete",
  "connector.call",
  "job.start",
]);

export type A2ATaskSourceKind = "bot_task" | "bot_delegation" | "ext_delegation" | "bot_dispatch" | "team_task";

/** Live CLI session metadata exposed optionally by `CliAgentHub` / scheduler. */
export interface A2ALiveSessionInfo {
  key: string;
  engine?: CliEngine;
  deviceId?: string;
  cwd?: string;
  online?: boolean;
  state?: string;
  archived?: boolean;
  permissions?: CliPermissionMode | A2APermissionMode;
  role?: string;
  capabilities?: readonly string[];
  allowedTools?: readonly string[];
}

export type A2ALiveSessionResolver = (sessionKey: string) => A2ALiveSessionInfo | null | undefined;

export interface A2ATaskCoordinatorOptions {
  clock?: () => number;
  resolveLiveSession?: A2ALiveSessionResolver;
}

/** Compact non-secret A2A lineage snapshot stored inside existing team JSON fields. */
export interface A2ATaskLaunchMeta {
  protocolVersion: number;
  parentTaskId: string | null;
  rootTaskId: string;
  assignmentId?: string;
  dispatchId?: string;
  version: number;
  idempotencyKey: string;
  role: string;
  sender: A2AAgentRef;
  receiver: A2AAgentRef;
  controller?: A2AAgentRef;
  supersededAssignments?: string[];
  ancestry?: string[];
  permissions?: A2APermissionScope;
  completionCriteria?: string[];
  contextSummaryRef?: Omit<A2AContextSummaryRef, "summary"> | null;
  handoffCount?: number;
}

interface A2AStoredContextRef extends Omit<A2AContextSummaryRef, "summary"> {
  summaryEnc?: string;
}

interface A2AStoredState {
  protocolVersion: number;
  taskId: string;
  parentTaskId: string | null;
  rootTaskId: string;
  sourceKind: A2ATaskSourceKind;
  assignmentId?: string;
  dispatchId?: string;
  runId?: string;
  sender: A2AAgentRef;
  receiver: A2AAgentRef;
  controller: A2AAgentRef;
  role: string;
  goalEnc?: string;
  completionCriteria?: string[];
  permissions: A2APermissionScope;
  workspaceRef: A2AWorkspaceRef;
  contextSummaryRef?: A2AStoredContextRef | null;
  status: A2ATaskStatus;
  version: number;
  idempotencyKey: string;
  delegateReceiptKey?: string;
  supersededAssignments?: string[];
  ancestry?: string[];
  handedOffFromCallId?: string;
  handoffCount: number;
  createdAt: number;
  updatedAt: number;
}

interface A2AStoredEventRecord {
  event: Omit<A2ATaskEvent, "summary" | "contextSummaryRef">;
  contextSummaryRef?: A2AStoredContextRef | null;
  summaryEnc?: string;
}

export interface A2AHandoffResult {
  ok: true;
  idempotent: boolean;
  taskId: string;
  rootTaskId: string;
  parentTaskId: string | null;
  assignmentId: string;
  version: number;
  envelope: A2ATaskEnvelope;
  event: A2ATaskEvent;
}

export interface A2ADelegationGuardInput {
  callId: string;
  parentTaskId: string;
  senderBotId: string;
  targetBotId: string;
  message: string;
  idempotencyKey?: unknown;
  requiredCapabilities?: unknown;
  topic?: unknown;
  maxDepth?: number;
}

export type A2ADelegationGuardResult =
  | { kind: "allow"; ancestry: string[]; requiredCapabilities?: string[]; idempotencyKey?: string; topic?: string }
  | { kind: "idempotent"; link: Row }
  | { kind: "idempotent_external"; taskId: string; status: string; payload?: Record<string, unknown> };

export type A2AExternalDelegationClaimResult =
  | {
      kind: "claimed";
      taskId: string;
      callId: string;
      ancestry: string[];
      requiredCapabilities?: string[];
      idempotencyKey: string;
      receiptKey: string;
      topic?: string;
    }
  | {
      kind: "replay";
      taskId: string;
      callId: string;
      status: string;
      payload?: Record<string, unknown>;
      receiptKey: string;
      idempotencyKey: string;
    }
  | {
      kind: "in_progress";
      taskId: string;
      callId: string;
      status: string;
      receiptKey: string;
      idempotencyKey: string;
    };

export interface A2ATeamReportGuardInput {
  runId: string;
  workerId: string;
  workerName: string;
  task: Row;
  assignmentId?: unknown;
  expectedVersion?: unknown;
  outcome: "succeeded" | "failed";
  verdict?: unknown;
  hasReviewGate: boolean;
  priorResult?: { outcome?: unknown; verdict?: unknown } | null;
}

export type A2ATeamReportGuardResult =
  | { action: "allow"; assignmentId: string; version: number }
  | { action: "idempotent"; assignmentId: string; version: number }
  | { action: "reject"; code: A2AProtocolError["code"]; message: string };

export interface A2ATeamWorkerActionGuardInput {
  command: "ask" | "escalate" | "note";
  workerId: string;
  workerName: string;
  task: Row | undefined;
  assignmentId?: unknown;
  hasReviewGate: boolean;
}

export type A2ATeamWorkerActionGuardResult =
  | { action: "allow"; assignmentId: string; version: number; requiresExplicitAssignment: boolean }
  | { action: "reject"; code: A2AProtocolError["code"]; message: string };

function parseJsonObject<T = Record<string, unknown>>(raw: unknown): T | undefined {
  if (typeof raw !== "string" || !raw.trim()) return undefined;
  try {
    const parsed = JSON.parse(raw) as unknown;
    return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? (parsed as T) : undefined;
  } catch {
    return undefined;
  }
}

function decryptSafe(store: CoreStore, value: unknown): string | undefined {
  if (typeof value !== "string" || !value) return undefined;
  try {
    return store.decrypt(value);
  } catch {
    return undefined;
  }
}

function sanitizeOptionalPath(raw: unknown): string | undefined {
  if (typeof raw !== "string") return undefined;
  const trimmed = raw.trim();
  if (!trimmed || Array.from(trimmed).length > A2A_LIMITS.path) return undefined;
  const isWin = /^(?:[A-Za-z]:[\\/]|\\\\)/.test(trimmed);
  const segs = isWin ? trimmed.split(/[\\/]/) : trimmed.split("/");
  if (segs.some((seg) => seg === "." || seg === "..")) return undefined;
  for (let i = 0; i < trimmed.length; i += 1) {
    const code = trimmed.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f || code === 0x85 || code === 0x2028 || code === 0x2029) return undefined;
  }
  return trimmed;
}

function toA2APermissionMode(raw: unknown): A2APermissionMode {
  if (raw === "full") return "full";
  if (raw === "readonly" || raw === "plan") return "readonly";
  if (raw === "scoped") return "scoped";
  return "default";
}

function mapBotTaskStatus(rawStatus: unknown, delegationStatus?: unknown): A2ATaskStatus {
  const ds = typeof delegationStatus === "string" ? delegationStatus : "";
  if (ds === "queued") return "delegated";
  if (ds === "running") return "in_progress";
  if (ds === "succeeded") return "accepted";
  if (ds === "failed") return "failed";
  if (ds === "cancelled") return "cancelled";

  switch (String(rawStatus ?? "")) {
    case "queued":
      return "created";
    case "running":
    case "cancelling":
      return "in_progress";
    case "awaiting_approval":
    case "paused":
    case "needs_reconciliation":
      return "blocked";
    case "succeeded":
      return "accepted";
    case "failed":
      return "failed";
    case "cancelled":
      return "cancelled";
    default:
      return "created";
  }
}

function mapDispatchStatus(rawStatus: unknown): A2ATaskStatus {
  switch (String(rawStatus ?? "")) {
    case "running":
      return "in_progress";
    case "reviewing":
      return "review_requested";
    case "needs_user":
      return "blocked";
    case "accepted":
      return "accepted";
    case "cancelled":
      return "cancelled";
    default:
      return "delegated";
  }
}

function mapTeamTaskStatus(rawStatus: unknown, assignmentStatus?: unknown, reviewPhase?: unknown): A2ATaskStatus {
  if (reviewPhase === "reviewing") return "review_requested";
  if (reviewPhase === "needs_decision") return "blocked";
  if (reviewPhase === "accepted") return "accepted";

  if (assignmentStatus === "starting") return "delegated";
  if (assignmentStatus === "running") return "in_progress";
  // A reported assignment is the durable delivery boundary. The legacy task row is
  // updated to succeeded/failed in the same report transaction, so raw task status
  // must not remap a just-reported success to terminal accepted before the A2A
  // delivered event is recorded. Review acceptance remains authoritative above.
  if (assignmentStatus === "reported") return "delivered";

  switch (String(rawStatus ?? "")) {
    case "waiting":
    case "ready":
      return "created";
    case "running":
      return "in_progress";
    case "blocked":
      return "blocked";
    case "succeeded":
      return "accepted";
    case "failed":
      return "failed";
    case "cancelled":
      return "cancelled";
    default:
      return "created";
  }
}

/**
 * Resolves unified task status so persisted A2A events/handoffs always take precedence over
 * legacy non-terminal or superseded rows, only reflecting legacy terminal cancellation/failure
 * if it occurred strictly after `saved.updatedAt` without an intervening handoff.
 */
function resolvePersistedStatus(
  saved: A2AStoredState | undefined,
  legacyStatus: A2ATaskStatus,
  legacyUpdatedAt: number,
  isHandedOff = false,
): A2ATaskStatus {
  if (!saved) return legacyStatus;
  if (isTerminalA2ATaskStatus(saved.status) || isHandedOff) {
    return saved.status;
  }
  if (
    isTerminalA2ATaskStatus(legacyStatus)
    && legacyUpdatedAt > saved.updatedAt
    && (legacyStatus === "cancelled" || legacyStatus === "failed")
  ) {
    return legacyStatus;
  }
  return saved.status;
}

function buildLeadAgentRef(sessionKey: string, engineHint?: CliEngine, role = BOT_TEAM_LEAD_ROLE): A2AAgentRef {
  const parsed = parseCliKey(sessionKey);
  const engine = engineHint ?? parsed?.engine;
  return {
    kind: "session",
    id: sessionKey,
    role,
    ...(engine ? { engine } : {}),
    ...(parsed?.deviceId ? { deviceId: parsed.deviceId } : {}),
    sessionKey,
    capabilities: deriveRoleCapabilities(role, "default"),
  };
}

function stripContextForAudit(
  store: CoreStore,
  ctx: A2AContextSummaryRef | null | undefined,
): A2AStoredContextRef | null | undefined {
  if (ctx === undefined) return undefined;
  if (ctx === null) return null;
  const { summary, ...rest } = ctx;
  return {
    ...rest,
    ...(summary ? { summaryEnc: store.encrypt(summary) } : {}),
  };
}

function restoreContextFromAudit(
  store: CoreStore,
  ctx: A2AStoredContextRef | null | undefined,
): A2AContextSummaryRef | null {
  if (!ctx) return null;
  const { summaryEnc, ...rest } = ctx;
  const summary = decryptSafe(store, summaryEnc);
  return {
    ...rest,
    ...(summary ? { summary } : {}),
  };
}

const NARROWER_MODE_RANK: Record<A2APermissionMode, number> = {
  readonly: 0,
  scoped: 1,
  default: 2,
  full: 3,
};

const READONLY_STRIPPED_CAPS = new Set(["workspace:write", "workspace:exec", "write", "edit", "exec"]);

function pickNarrowerPermissions(
  current: A2APermissionScope,
  required: Partial<A2APermissionScope> | undefined,
  targetCapabilities: readonly string[],
  targetAllowedTools?: readonly string[],
  targetMode?: A2APermissionMode,
): A2APermissionScope {
  let mode = current.mode;
  if (targetMode && NARROWER_MODE_RANK[targetMode] < NARROWER_MODE_RANK[mode]) {
    mode = targetMode;
  }
  if (required?.mode && NARROWER_MODE_RANK[required.mode] < NARROWER_MODE_RANK[mode]) {
    mode = required.mode;
  }

  const intersectTools = (base: readonly string[] | undefined, next: readonly string[] | undefined): string[] | undefined => {
    if (!next) return base ? [...base] : undefined;
    if (!base) return [...next];
    const allowed = new Set(base);
    return next.filter((t) => allowed.has(t));
  };
  let allowedTools = current.allowedTools ? [...current.allowedTools] : undefined;
  if (targetAllowedTools !== undefined) {
    allowedTools = intersectTools(allowedTools, targetAllowedTools);
  }
  if (required?.allowedTools) {
    allowedTools = intersectTools(allowedTools, required.allowedTools);
  }

  const normCaps = (items: readonly string[]) =>
    items.map((c) => c.trim().toLowerCase()).filter(Boolean);
  const normBaseCaps = normCaps(current.capabilities ?? deriveRoleCapabilities(DEFAULT_WORKER_ROLE, mode));
  const normTargetCaps = normCaps(targetCapabilities);
  const rawNextCaps = required?.capabilities?.length
    ? [...new Set(normCaps(required.capabilities).filter((c) => normTargetCaps.includes(c) || normBaseCaps.includes(c)))]
    : [...new Set(normTargetCaps.length ? normTargetCaps : normBaseCaps)];
  const nextCaps = mode === "readonly"
    ? rawNextCaps.filter((c) => !READONLY_STRIPPED_CAPS.has(c))
    : rawNextCaps;

  const allowHandoff = required?.allowHandoff !== undefined ? required.allowHandoff : current.allowHandoff;
  const maxDepth =
    required?.maxDepth !== undefined && current.maxDepth !== undefined
      ? Math.min(required.maxDepth, current.maxDepth)
      : required?.maxDepth ?? current.maxDepth;

  return {
    mode,
    capabilities: nextCaps,
    ...(allowedTools !== undefined ? { allowedTools } : {}),
    ...(allowHandoff !== undefined ? { allowHandoff } : {}),
    ...(maxDepth !== undefined ? { maxDepth } : {}),
  };
}

function collectBotDelegationAncestry(store: CoreStore, parentTaskId: string): string[] {
  const chain: string[] = [];
  let cursor: string | null = parentTaskId;
  const seenTasks = new Set<string>();
  while (cursor && !seenTasks.has(cursor) && seenTasks.size < 32) {
    seenTasks.add(cursor);
    const link = store.get("SELECT * FROM a2a_messages WHERE child_task_id=?", cursor);
    if (!link) break;
    chain.unshift(`bot:${String(link.sender_bot_id)}`);
    cursor = String(link.parent_task_id);
  }
  return chain;
}

function readBotPolicyScope(store: CoreStore, botId: string): {
  mode: A2APermissionMode;
  canDelegate: boolean;
  allowedTools?: string[];
} {
  const row = store.get("SELECT policy_json FROM bot_policies WHERE bot_id=?", botId);
  const parsed = parseJsonObject<{ tools?: unknown; inheritDefaults?: unknown }>(row?.policy_json);
  if (parsed && parsed.inheritDefaults === false && Array.isArray(parsed.tools)) {
    const tools = parsed.tools.map((t) => String(t).trim()).filter(Boolean);
    const toolSet = new Set(tools);
    const hasWrite = tools.some((t) => WRITE_TOOLS.has(t));
    return {
      mode: hasWrite ? "scoped" : "readonly",
      canDelegate: toolSet.has("agent.delegate"),
      allowedTools: tools,
    };
  }
  return { mode: "default", canDelegate: true };
}

function buildBotAgentRef(
  store: CoreStore,
  botId: string,
  role: string,
  modeOverride?: A2APermissionMode,
): { agent: A2AAgentRef; mode: A2APermissionMode; allowedTools?: string[] } {
  const bot = store.get("SELECT id, name FROM bots WHERE id=?", botId);
  const isExternal = store.isExternalBot(botId);
  const label = bot?.name ? String(bot.name) : undefined;

  if (isExternal) {
    const mode = modeOverride ?? "default";
    return {
      mode,
      agent: {
        kind: "external_bot",
        id: botId,
        role,
        ...(label ? { label } : {}),
        capabilities: deriveRoleCapabilities(role, mode),
      },
    };
  }

  const policy = bot ? readBotPolicyScope(store, botId) : { mode: "default" as const, canDelegate: true };
  const mode = modeOverride ?? policy.mode;
  const baseCaps = deriveRoleCapabilities(role, mode);
  const caps = policy.canDelegate
    ? [...new Set([...baseCaps, "handoff", "orchestrate"])]
    : baseCaps.filter((cap) => cap !== "handoff" && cap !== "orchestrate");

  return {
    mode,
    allowedTools: policy.allowedTools,
    agent: {
      kind: "bot",
      id: botId,
      role,
      ...(label ? { label } : {}),
      capabilities: caps,
    },
  };
}

function loadLatestStoredState(store: CoreStore, taskId: string): A2AStoredState | undefined {
  const row = store.get(
    `SELECT details_json FROM audit_records
      WHERE workspace_id=? AND entity_type=? AND entity_id=? AND action=?
      ORDER BY created_at DESC, rowid DESC LIMIT 1`,
    store.workspace,
    A2A_AUDIT_ENTITY,
    taskId,
    A2A_AUDIT_STATE_ACTION,
  );
  if (!row) return undefined;
  const parsed = parseJsonObject<A2AStoredState>(row.details_json);
  if (!parsed || typeof parsed.taskId !== "string") return undefined;
  return parsed;
}

function dispatchTaskId(dispatchId: string): string {
  return `dispatch:${dispatchId}`;
}

function externalTaskId(callId: string): string {
  return `ext:${callId}`;
}

function buildDelegationRequestHash(params: {
  parentTaskId: string;
  senderBotId: string;
  targetBotId: string;
  message: string;
  requiredCapabilities: readonly string[];
  maxDepth: number;
  topic: string | null;
}): string {
  return hash(
    canonical({
      parentTaskId: params.parentTaskId,
      senderBotId: params.senderBotId,
      targetBotId: params.targetBotId,
      message: params.message,
      requiredCapabilities: [...params.requiredCapabilities],
      maxDepth: params.maxDepth,
      topic: params.topic,
    }),
  );
}

/**
 * Maps an existing `a2a_messages` Bot delegation row into a validated `A2ATaskEnvelope`.
 */
export function mapBotDelegationToA2AEnvelope(store: CoreStore, rowOrCallId: Row | string): A2ATaskEnvelope {
  const link = typeof rowOrCallId === "string"
    ? store.get("SELECT * FROM a2a_messages WHERE call_id=? OR child_task_id=? OR id=?", rowOrCallId, rowOrCallId, rowOrCallId)
    : rowOrCallId;
  if (!link) throw new A2AProtocolError("not_found", "未找到对应的 Bot 委派任务");

  const childTaskId = String(link.child_task_id);
  const childTask = store.get("SELECT * FROM tasks WHERE id=?", childTaskId);
  const saved = loadLatestStoredState(store, childTaskId);

  const depth = Math.max(1, Number(link.depth ?? 1));
  const sender = saved?.sender ?? buildBotAgentRef(store, String(link.sender_bot_id), BOT_TEAM_LEAD_ROLE).agent;
  const receiverInfo = buildBotAgentRef(store, String(link.receiver_bot_id), saved?.role ?? DEFAULT_TASK_ROLE);
  const receiver = saved?.receiver ?? receiverInfo.agent;
  const goal =
    decryptSafe(store, saved?.goalEnc)
    ?? (String(link.payload ?? "").trim() || String(childTask?.objective ?? "委派任务"));
  const ancestry = saved?.ancestry ?? collectBotDelegationAncestry(store, childTaskId);
  const restoredCtx = restoreContextFromAudit(store, saved?.contextSummaryRef);
  const legacyStatus = mapBotTaskStatus(childTask?.status, link.status);
  const legacyUpdatedAt = Number(link.finished_at ?? childTask?.ended_at ?? link.created_at ?? 0);
  const isHandedOff = Boolean(saved?.handedOffFromCallId && saved.handedOffFromCallId === String(link.call_id));
  const status = resolvePersistedStatus(saved, legacyStatus, legacyUpdatedAt, isHandedOff);
  const version = Math.max(1, Number(childTask?.version ?? 1), Number(saved?.version ?? 1));
  const permissions: A2APermissionScope = saved?.permissions ?? {
    mode: receiverInfo.mode,
    capabilities: receiver.capabilities,
    ...(receiverInfo.allowedTools ? { allowedTools: receiverInfo.allowedTools } : {}),
    allowHandoff: depth < 3,
    maxDepth: 3,
  };

  return parseA2ATaskEnvelope(
    {
      protocolVersion: A2A_PROTOCOL_VERSION,
      taskId: childTaskId,
      parentTaskId: String(link.parent_task_id),
      rootTaskId: String(link.root_task_id),
      assignmentId: saved?.assignmentId ?? String(link.call_id),
      sender,
      receiver,
      role: saved?.role ?? receiver.role,
      goal,
      completionCriteria: saved?.completionCriteria ?? [],
      permissions,
      workspaceRef: saved?.workspaceRef ?? {
        workspaceId: store.workspace,
        conversationId: String(link.child_conversation_id),
      },
      contextSummaryRef: restoredCtx ?? {
        kind: "handover",
        refId: String(link.call_id),
        ...(ancestry.length ? { ancestry } : {}),
      },
      status,
      version,
      idempotencyKey: saved?.idempotencyKey ?? `a2a:${String(link.call_id)}`,
      createdAt: Number(link.created_at ?? childTask?.created_at ?? 0),
      updatedAt: Number(saved?.updatedAt ?? link.finished_at ?? link.created_at ?? 0),
    },
    { allowSelfParticipant: true },
  );
}

/**
 * Maps an existing `bot_cli_dispatches` row (Bot -> Lead Session dispatch) into a validated `A2ATaskEnvelope`.
 */
export function mapBotDispatchToA2AEnvelope(store: CoreStore, rowOrDispatchId: Row | string): A2ATaskEnvelope {
  const cleanId = typeof rowOrDispatchId === "string"
    ? rowOrDispatchId.replace(/^dispatch:/, "")
    : undefined;
  const row = cleanId
    ? store.get("SELECT * FROM bot_cli_dispatches WHERE id=?", cleanId)
    : (rowOrDispatchId as Row);
  if (!row) throw new A2AProtocolError("not_found", "未找到对应的 Bot->主控派活记录");

  const dId = String(row.id);
  const taskId = dispatchTaskId(dId);
  const saved = loadLatestStoredState(store, taskId);

  const sessionKey = String(row.session_key);
  const parsedKey = parseCliKey(sessionKey);
  const cliSession = store.get("SELECT engine, device_id, cwd FROM cli_agent_sessions WHERE key=?", sessionKey);
  const engine = cliSession?.engine && isCliEngine(cliSession.engine) ? cliSession.engine : parsedKey?.engine;
  const cwd = sanitizeOptionalPath(cliSession?.cwd);

  let criteria: string[] = [];
  if (saved?.completionCriteria) {
    criteria = saved.completionCriteria;
  } else {
    try {
      const parsedCriteria = JSON.parse(String(row.done_when_json ?? "[]")) as unknown;
      if (Array.isArray(parsedCriteria)) {
        criteria = parsedCriteria.map((item) => String(item).trim()).filter(Boolean).slice(0, A2A_LIMITS.criteriaMax);
      }
    } catch {
      criteria = [];
    }
  }

  const sender = saved?.sender ?? buildBotAgentRef(store, String(row.bot_id), BOT_TEAM_LEAD_ROLE).agent;
  const receiver = saved?.receiver ?? buildLeadAgentRef(sessionKey, engine, BOT_TEAM_LEAD_ROLE);
  const parentTaskId = saved?.parentTaskId ?? null;
  const rootTaskId = saved?.rootTaskId ?? taskId;
  const version = saved ? saved.version : Math.max(1, 1 + Number(row.rework_count ?? 0));
  const restoredCtx = restoreContextFromAudit(store, saved?.contextSummaryRef);
  const goal =
    decryptSafe(store, saved?.goalEnc)
    ?? (String(row.title ?? "").trim() || `派发任务 ${dId}`);
  const legacyStatus = mapDispatchStatus(row.status);
  const legacyUpdatedAt = Number(row.updated_at ?? row.created_at ?? 0);
  const status = resolvePersistedStatus(saved, legacyStatus, legacyUpdatedAt);

  return parseA2ATaskEnvelope(
    {
      protocolVersion: A2A_PROTOCOL_VERSION,
      taskId,
      parentTaskId,
      rootTaskId,
      ...(saved?.assignmentId ? { assignmentId: saved.assignmentId } : {}),
      dispatchId: dId,
      sender,
      receiver,
      role: saved?.role ?? BOT_TEAM_LEAD_ROLE,
      goal,
      completionCriteria: criteria,
      permissions: saved?.permissions ?? {
        mode: "default",
        capabilities: deriveRoleCapabilities(BOT_TEAM_LEAD_ROLE, "default"),
        allowHandoff: true,
        maxDepth: A2A_LIMITS.maxDepth,
      },
      workspaceRef: saved?.workspaceRef ?? {
        workspaceId: store.workspace,
        ...(cwd ? { cwd } : {}),
        ...(cliSession?.device_id ? { deviceId: String(cliSession.device_id) } : parsedKey?.deviceId ? { deviceId: parsedKey.deviceId } : {}),
        ...(row.conversation_id ? { conversationId: String(row.conversation_id) } : {}),
      },
      contextSummaryRef: restoredCtx ?? {
        kind: "handover",
        refId: dId,
        ...(saved?.ancestry?.length ? { ancestry: saved.ancestry } : {}),
      },
      status,
      version,
      idempotencyKey: saved?.idempotencyKey ?? `dispatch:${dId}:v1`,
      createdAt: Number(row.created_at ?? 0),
      updatedAt: Number(saved?.updatedAt ?? row.updated_at ?? row.created_at ?? 0),
    },
    { allowSelfParticipant: true },
  );
}

/**
 * Maps a `cli_team_tasks` row (and its run, worker, active dispatch, and optional upstream Bot dispatch)
 * into a validated `A2ATaskEnvelope`, preserving legacy rows cleanly.
 */
export function mapTeamAssignmentToA2AEnvelope(store: CoreStore, taskIdOrRow: string | Row): A2ATaskEnvelope {
  const task = typeof taskIdOrRow === "string"
    ? store.get("SELECT * FROM cli_team_tasks WHERE id=?", taskIdOrRow)
    : taskIdOrRow;
  if (!task) throw new A2AProtocolError("not_found", "未找到对应的 Team 子任务");

  const tId = String(task.id);
  const runId = String(task.run_id);
  const run = store.get("SELECT * FROM cli_team_runs WHERE id=?", runId);
  if (!run) throw new A2AProtocolError("not_found", "未找到所属协作 run");

  const worker = task.worker_id
    ? store.get("SELECT * FROM cli_team_workers WHERE id=?", String(task.worker_id))
    : undefined;
  const latestDispatch = store.get(
    "SELECT * FROM cli_team_dispatches WHERE task_id=? ORDER BY created_at DESC, rowid DESC LIMIT 1",
    tId,
  );
  const review = worker ? reviewFor(store, String(worker.id)) : undefined;

  const launchObj = parseJsonObject<Record<string, unknown>>(task.launch_json);
  const launchA2a = launchObj?.a2a && typeof launchObj.a2a === "object"
    ? (launchObj.a2a as Partial<A2ATaskLaunchMeta>)
    : undefined;
  const limitsObj = parseJsonObject<Record<string, unknown>>(run.limits_json);
  const runA2a = limitsObj?.a2a && typeof limitsObj.a2a === "object"
    ? (limitsObj.a2a as Partial<A2ATaskLaunchMeta>)
    : undefined;
  const saved = loadLatestStoredState(store, tId);

  const dispatchLink = teamDispatchLink(store, runId);
  const upstreamDispatchId =
    launchA2a?.dispatchId
    ?? dispatchLink.dispatchId
    ?? openDispatchForTeamRun(store, runId)?.id;
  const upstreamDispatchState = upstreamDispatchId
    ? loadLatestStoredState(store, dispatchTaskId(upstreamDispatchId))
    : undefined;

  const parentTaskId =
    saved?.parentTaskId
    ?? launchA2a?.parentTaskId
    ?? (upstreamDispatchId ? dispatchTaskId(upstreamDispatchId) : null);
  const rootTaskId =
    saved?.rootTaskId
    ?? launchA2a?.rootTaskId
    ?? runA2a?.rootTaskId
    ?? upstreamDispatchState?.rootTaskId
    ?? parentTaskId
    ?? tId;

  const role = saved?.role ?? (task.role ? String(task.role) : worker?.role ? String(worker.role) : launchA2a?.role ?? DEFAULT_WORKER_ROLE);
  const permMode = toA2APermissionMode(launchObj?.permissions ?? worker?.permissions);
  const sender = saved?.sender ?? launchA2a?.sender ?? buildLeadAgentRef(String(run.lead_key));
  const receiver: A2AAgentRef = saved?.receiver ?? launchA2a?.receiver ?? (
    worker
      ? {
          kind: "worker",
          id: String(worker.id),
          role,
          label: String(worker.name),
          ...(isCliEngine(worker.engine) ? { engine: worker.engine } : {}),
          ...(worker.device_id ? { deviceId: String(worker.device_id) } : {}),
          ...(worker.session_key ? { sessionKey: String(worker.session_key) } : {}),
          capabilities: deriveRoleCapabilities(role, permMode),
        }
      : buildLeadAgentRef(String(run.lead_key), undefined, role)
  );

  const goalFromSpec = decryptSafe(store, task.spec);
  const fitGoal = (value: string | undefined): string | undefined => {
    const trimmed = value?.trim();
    return trimmed && Array.from(trimmed).length <= A2A_LIMITS.goal ? trimmed : undefined;
  };
  const goal =
    fitGoal(decryptSafe(store, saved?.goalEnc))
    ?? fitGoal(typeof launchObj?.goal === "string" ? launchObj.goal : undefined)
    ?? fitGoal(goalFromSpec)
    ?? fitGoal(String(task.title || ""))
    ?? "协作任务";

  const version = saved ? saved.version : Math.max(1, Number(task.rounds ?? 1), Number(launchA2a?.version ?? 1));
  const ancestry = saved?.ancestry ?? launchA2a?.ancestry ?? upstreamDispatchState?.ancestry ?? [];
  const restoredCtx = restoreContextFromAudit(store, saved?.contextSummaryRef);
  const baseCtx = restoredCtx ?? launchA2a?.contextSummaryRef ?? null;

  const legacyStatus = mapTeamTaskStatus(task.status, latestDispatch?.status, review?.phase);
  const legacyUpdatedAt = Number(latestDispatch?.updated_at ?? task.updated_at ?? task.created_at ?? 0);
  const status = resolvePersistedStatus(saved, legacyStatus, legacyUpdatedAt, Boolean(saved?.handoffCount));

  const cwd = sanitizeOptionalPath(worker?.cwd ?? launchObj?.cwd ?? run.cwd);
  const repoRoot = sanitizeOptionalPath(run.cwd);
  const assignmentId = saved?.handoffCount
    ? saved.assignmentId
    : (latestDispatch ? String(latestDispatch.id) : saved?.assignmentId ?? launchA2a?.assignmentId);
  const permissions: A2APermissionScope = saved?.permissions ?? launchA2a?.permissions ?? {
    mode: permMode,
    capabilities: deriveRoleCapabilities(role, permMode),
    allowHandoff: true,
    maxDepth: A2A_LIMITS.maxDepth,
  };

  return parseA2ATaskEnvelope(
    {
      protocolVersion: A2A_PROTOCOL_VERSION,
      taskId: tId,
      parentTaskId,
      rootTaskId,
      ...(assignmentId ? { assignmentId } : {}),
      ...(upstreamDispatchId ? { dispatchId: upstreamDispatchId } : {}),
      runId,
      sender,
      receiver,
      role,
      goal,
      completionCriteria: saved?.completionCriteria ?? launchA2a?.completionCriteria ?? [],
      permissions,
      workspaceRef: saved?.workspaceRef ?? {
        workspaceId: store.workspace,
        ...(cwd ? { cwd } : {}),
        ...(repoRoot ? { repoRoot } : {}),
        ...(worker?.device_id ? { deviceId: String(worker.device_id) } : run.device_id ? { deviceId: String(run.device_id) } : {}),
        ...(worker?.base_ref ? { baseRef: String(worker.base_ref) } : {}),
      },
      contextSummaryRef: baseCtx
        ? { ...baseCtx, ...(ancestry.length ? { ancestry } : {}) }
        : { kind: "handover", refId: tId, ...(ancestry.length ? { ancestry } : {}) },
      status,
      version,
      idempotencyKey: saved?.idempotencyKey ?? launchA2a?.idempotencyKey ?? `team:${tId}`,
      createdAt: Number(task.created_at ?? 0),
      updatedAt: Number(saved?.updatedAt ?? latestDispatch?.updated_at ?? task.updated_at ?? task.created_at ?? 0),
    },
    { allowSelfParticipant: true },
  );
}

/**
 * Coordinates unified A2A task envelopes, events, validation guards, and task handoffs
 * on top of existing `a2a_messages`, `bot_cli_dispatches`, `cli_team_*`, `audit_records`,
 * and `command_receipts` storage without introducing a parallel task system.
 */
export class A2ATaskCoordinator {
  private readonly clock: () => number;
  private liveSessionResolver?: A2ALiveSessionResolver;

  constructor(
    private readonly store: CoreStore,
    clockOrOptions: (() => number) | A2ATaskCoordinatorOptions = now,
  ) {
    if (typeof clockOrOptions === "function") {
      this.clock = clockOrOptions;
    } else {
      this.clock = clockOrOptions.clock ?? now;
      this.liveSessionResolver = clockOrOptions.resolveLiveSession;
    }
  }

  /** Attaches a live session resolver (e.g., from `CliAgentHub`) once initialized. */
  registerLiveSessionResolver(resolver: A2ALiveSessionResolver): void {
    this.liveSessionResolver = resolver;
  }

  resolveRootTaskId(taskId: string): string {
    let cursor: string | null = taskId;
    const seen = new Set<string>();
    let root = taskId;
    while (cursor && !seen.has(cursor) && seen.size < 32) {
      seen.add(cursor);
      const saved = loadLatestStoredState(this.store, cursor);
      if (saved) {
        root = saved.rootTaskId;
        if (saved.rootTaskId !== cursor) {
          cursor = saved.rootTaskId;
          continue;
        }
        break;
      }
      const delegation = this.store.get("SELECT root_task_id, parent_task_id FROM a2a_messages WHERE child_task_id=?", cursor);
      if (delegation) {
        root = String(delegation.root_task_id);
        break;
      }
      const teamTask = this.store.get("SELECT run_id, launch_json FROM cli_team_tasks WHERE id=?", cursor);
      if (teamTask) {
        const launch = parseJsonObject<Record<string, unknown>>(teamTask.launch_json);
        const launchA2a = launch?.a2a as Partial<A2ATaskLaunchMeta> | undefined;
        if (launchA2a?.rootTaskId) {
          root = launchA2a.rootTaskId;
          if (launchA2a.rootTaskId !== cursor) {
            cursor = launchA2a.rootTaskId;
            continue;
          }
          break;
        }
        const upstream = teamDispatchLink(this.store, String(teamTask.run_id)).dispatchId
          ?? openDispatchForTeamRun(this.store, String(teamTask.run_id))?.id;
        if (upstream) {
          cursor = dispatchTaskId(upstream);
          root = cursor;
          continue;
        }
        break;
      }
      break;
    }
    return root;
  }

  resolveEnvelope(taskId: string): A2ATaskEnvelope {
    if (taskId.startsWith("dispatch:")) {
      return mapBotDispatchToA2AEnvelope(this.store, taskId);
    }
    if (taskId.startsWith("ext:")) {
      const saved = loadLatestStoredState(this.store, taskId);
      if (!saved) throw new A2AProtocolError("not_found", `未找到外部委派任务：${taskId}`, { taskId });
      return this.envelopeFromStoredState(saved);
    }
    const teamTask = this.store.get("SELECT * FROM cli_team_tasks WHERE id=?", taskId);
    if (teamTask) {
      return mapTeamAssignmentToA2AEnvelope(this.store, teamTask);
    }
    const delegation = this.store.get("SELECT * FROM a2a_messages WHERE child_task_id=?", taskId);
    if (delegation) {
      return mapBotDelegationToA2AEnvelope(this.store, delegation);
    }
    const botTask = this.store.get("SELECT * FROM tasks WHERE id=?", taskId);
    if (botTask) {
      return this.mapRootBotTaskToEnvelope(botTask);
    }
    throw new A2AProtocolError("not_found", `未找到任务：${taskId}`, { taskId });
  }

  listEvents(taskId: string): A2ATaskEvent[] {
    const rows = this.store.all(
      `SELECT details_json FROM audit_records
        WHERE workspace_id=? AND entity_type=? AND entity_id=? AND action=?
        ORDER BY created_at ASC, rowid ASC`,
      this.store.workspace,
      A2A_AUDIT_ENTITY,
      taskId,
      A2A_AUDIT_EVENT_ACTION,
    );
    const out: A2ATaskEvent[] = [];
    for (const row of rows) {
      const parsed = parseJsonObject<A2AStoredEventRecord>(row.details_json);
      if (!parsed?.event) continue;
      const summary = decryptSafe(this.store, parsed.summaryEnc);
      const contextSummaryRef = parsed.contextSummaryRef === undefined
        ? undefined
        : restoreContextFromAudit(this.store, parsed.contextSummaryRef);
      out.push(
        parseA2ATaskEvent(
          {
            ...parsed.event,
            ...(contextSummaryRef !== undefined ? { contextSummaryRef } : {}),
            ...(summary ? { summary } : {}),
          },
          { allowSelfParticipant: true },
        ),
      );
    }
    return out;
  }

  /**
   * Checks Bot->Bot (local and external) `agent.delegate` eligibility against idempotency,
   * capability requirements, and combined Bot + Handoff delegation ancestry.
   */
  checkBotDelegation(input: A2ADelegationGuardInput): A2ADelegationGuardResult {
    return this.prepareBotDelegation(input, false);
  }

  /**
   * Atomically validates and claims a local Bot->Bot `agent.delegate` idempotency key inside a
   * SQLite `BEGIN IMMEDIATE` transaction so concurrent callers cannot both create child tasks.
   */
  claimBotDelegation(input: A2ADelegationGuardInput): A2ADelegationGuardResult {
    return this.store.transaction(() => this.prepareBotDelegation(input, true));
  }

  private prepareBotDelegation(input: A2ADelegationGuardInput, claimReceipt: boolean): A2ADelegationGuardResult {
    const reqKey = typeof input.idempotencyKey === "string" && input.idempotencyKey.trim()
      ? input.idempotencyKey.trim()
      : undefined;
    const requiredCaps = Array.isArray(input.requiredCapabilities)
      ? [...new Set(input.requiredCapabilities.map((c) => String(c).trim().toLowerCase()).filter(Boolean))]
      : undefined;
    const topicStr = typeof input.topic === "string" && input.topic.trim() ? input.topic.trim() : null;

    const parentSaved = loadLatestStoredState(this.store, input.parentTaskId);
    const requestedMaxDepth = parentSaved?.permissions?.maxDepth !== undefined
      ? Math.min(parentSaved.permissions.maxDepth, input.maxDepth ?? 3)
      : (input.maxDepth ?? 3);

    const receiptKey = reqKey ? `${input.parentTaskId}:${reqKey}` : undefined;
    const reqHash = reqKey
      ? buildDelegationRequestHash({
          parentTaskId: input.parentTaskId,
          senderBotId: input.senderBotId,
          targetBotId: input.targetBotId,
          message: input.message,
          requiredCapabilities: requiredCaps ?? [],
          maxDepth: requestedMaxDepth,
          topic: topicStr,
        })
      : undefined;

    const resolveExistingReceipt = (
      receipt: { requestHash: string; result: Record<string, unknown> },
    ): A2ADelegationGuardResult => {
      if (receipt.requestHash !== reqHash) {
        throw new A2AProtocolError("idempotency_conflict", "相同的委派 idempotencyKey 不可用于不同参数请求");
      }
      if (receipt.result.external === true) {
        return {
          kind: "idempotent_external",
          taskId: String(receipt.result.taskId ?? ""),
          status: String(receipt.result.status ?? "in_progress"),
          ...(receipt.result.payload && typeof receipt.result.payload === "object"
            ? { payload: receipt.result.payload as Record<string, unknown> }
            : {}),
        };
      }
      if (receipt.result.status === "claiming") {
        throw new A2AProtocolError("idempotency_conflict", "相同的委派 idempotencyKey 正在创建中，请勿并发重入");
      }
      const existingId = typeof receipt.result.linkId === "string" ? receipt.result.linkId : "";
      const existing = existingId
        ? this.store.get("SELECT * FROM a2a_messages WHERE id=?", existingId)
        : undefined;
      if (existing) {
        return { kind: "idempotent", link: existing };
      }
      throw new A2AProtocolError("idempotency_conflict", "相同的委派 idempotencyKey 已占用但委派记录不可用");
    };

    if (receiptKey) {
      const receipt = this.readReceipt(A2A_DELEGATE_COMMAND, receiptKey);
      if (receipt) {
        return resolveExistingReceipt(receipt);
      }
    }

    const targetIsExternal = this.store.isExternalBot(input.targetBotId);
    const targetExists = targetIsExternal
      || Boolean(this.store.get("SELECT 1 FROM bots WHERE id=? AND status=?", input.targetBotId, "active"));
    if (!targetExists) {
      throw new A2AProtocolError("not_found", "目标助手不存在或已归档");
    }

    const senderInfo = buildBotAgentRef(this.store, input.senderBotId, BOT_TEAM_LEAD_ROLE);
    const targetInfo = buildBotAgentRef(this.store, input.targetBotId, DEFAULT_TASK_ROLE);

    const ancestry = new Set<string>(collectBotDelegationAncestry(this.store, input.parentTaskId));
    for (const entry of parentSaved?.ancestry ?? []) ancestry.add(entry);
    ancestry.add(agentIdentityKey(senderInfo.agent));

    const nextAncestry = detectA2ADelegationCycle({
      ancestry: [...ancestry],
      from: senderInfo.agent,
      to: targetInfo.agent,
      maxDepth: requestedMaxDepth,
    });

    if (requiredCaps?.length) {
      checkA2APermissionCompatibility({
        currentPermissions: parentSaved?.permissions ?? {
          mode: senderInfo.mode,
          capabilities: senderInfo.agent.capabilities,
          ...(senderInfo.allowedTools ? { allowedTools: senderInfo.allowedTools } : {}),
          allowHandoff: true,
          maxDepth: requestedMaxDepth,
        },
        requiredCapabilities: requiredCaps,
        targetAgent: targetInfo.agent,
        targetRole: targetInfo.agent.role,
        targetPermissions: {
          mode: targetInfo.mode,
          capabilities: targetInfo.agent.capabilities,
          ...(targetInfo.allowedTools ? { allowedTools: targetInfo.allowedTools } : {}),
        },
      });
    }

    if (claimReceipt && receiptKey && reqHash) {
      const claimed = this.tryClaimReceipt(A2A_DELEGATE_COMMAND, receiptKey, reqHash, {
        status: "claiming",
        callId: input.callId,
      });
      if (!claimed) {
        const raced = this.readReceipt(A2A_DELEGATE_COMMAND, receiptKey);
        if (!raced) {
          throw new A2AProtocolError("idempotency_conflict", "无法抢占本地委派幂等收据");
        }
        return resolveExistingReceipt(raced);
      }
    }

    return {
      kind: "allow",
      ancestry: nextAncestry,
      ...(requiredCaps?.length ? { requiredCapabilities: requiredCaps } : {}),
      ...(reqKey ? { idempotencyKey: reqKey } : {}),
      ...(topicStr ? { topic: topicStr } : {}),
    };
  }

  /** Records initial unified A2A state and `delegated` event for a local Bot delegation. */
  recordBotDelegationCreated(params: {
    link: Row;
    idempotencyKey?: string;
    ancestry: string[];
    requiredCapabilities?: string[];
    maxDepth?: number;
    topic?: string;
  }): void {
    const { link, ancestry, requiredCapabilities } = params;
    const childTaskId = String(link.child_task_id);
    const parentTaskId = String(link.parent_task_id);
    const rootTaskId = String(link.root_task_id);
    const callId = String(link.call_id);
    const createdAt = Number(link.created_at ?? this.clock());
    const depth = Math.max(1, Number(link.depth ?? 1));
    const maxDepth = params.maxDepth ?? 3;
    const idempotencyKey = params.idempotencyKey ?? `a2a:${callId}`;

    const sender = buildBotAgentRef(this.store, String(link.sender_bot_id), BOT_TEAM_LEAD_ROLE).agent;
    const receiverInfo = buildBotAgentRef(this.store, String(link.receiver_bot_id), DEFAULT_TASK_ROLE);
    const permissions: A2APermissionScope = {
      mode: receiverInfo.mode,
      capabilities: receiverInfo.agent.capabilities,
      ...(receiverInfo.allowedTools ? { allowedTools: receiverInfo.allowedTools } : {}),
      allowHandoff: depth < maxDepth,
      maxDepth,
    };

    const state: A2AStoredState = {
      protocolVersion: A2A_PROTOCOL_VERSION,
      taskId: childTaskId,
      parentTaskId,
      rootTaskId,
      sourceKind: "bot_delegation",
      assignmentId: callId,
      sender,
      receiver: receiverInfo.agent,
      controller: receiverInfo.agent,
      role: receiverInfo.agent.role,
      completionCriteria: [],
      permissions,
      workspaceRef: {
        workspaceId: this.store.workspace,
        conversationId: String(link.child_conversation_id),
      },
      contextSummaryRef: {
        kind: "handover",
        refId: callId,
        ancestry,
      },
      status: "delegated",
      version: 1,
      idempotencyKey,
      ancestry,
      handoffCount: 0,
      createdAt,
      updatedAt: createdAt,
    };
    this.saveState(state);
    this.appendEvent(
      parseA2ATaskEvent(
        {
          protocolVersion: A2A_PROTOCOL_VERSION,
          eventId: id(),
          kind: "delegated",
          taskId: childTaskId,
          parentTaskId,
          rootTaskId,
          assignmentId: callId,
          sender,
          receiver: receiverInfo.agent,
          role: receiverInfo.agent.role,
          fromStatus: "created",
          toStatus: "delegated",
          version: 1,
          idempotencyKey: `${idempotencyKey}:delegated`,
          contextSummaryRef: { kind: "handover", refId: callId, ancestry },
          occurredAt: createdAt,
        },
        { allowSelfParticipant: true },
      ),
    );

    if (params.idempotencyKey) {
      const receiptKey = `${parentTaskId}:${params.idempotencyKey}`;
      const reqHash = buildDelegationRequestHash({
        parentTaskId,
        senderBotId: String(link.sender_bot_id),
        targetBotId: String(link.receiver_bot_id),
        message: String(link.payload ?? ""),
        requiredCapabilities: requiredCapabilities ?? [],
        maxDepth,
        topic: params.topic ?? null,
      });
      const finalReceipt = { linkId: String(link.id), childTaskId };
      const existingReceipt = this.readReceipt(A2A_DELEGATE_COMMAND, receiptKey);
      if (existingReceipt) {
        if (existingReceipt.requestHash !== reqHash) {
          throw new A2AProtocolError("idempotency_conflict", "相同的委派 idempotencyKey 不可用于不同参数请求");
        }
        if (existingReceipt.result.status === "claiming") {
          this.store.run(
            `UPDATE command_receipts SET result_json=?
              WHERE workspace_id=? AND actor_user_id=? AND command_type=? AND idempotency_key=? AND request_hash=?`,
            JSON.stringify(finalReceipt),
            this.store.workspace,
            this.store.owner,
            A2A_DELEGATE_COMMAND,
            receiptKey,
            reqHash,
          );
        } else if (existingReceipt.result.linkId !== String(link.id)) {
          throw new A2AProtocolError("idempotency_conflict", "相同的委派 idempotencyKey 已被其他委派占用");
        }
      } else {
        this.writeReceipt(A2A_DELEGATE_COMMAND, receiptKey, reqHash, finalReceipt);
      }
    }
  }

  /**
   * Atomically claims or replays an external Bot delegation inside a single SQLite transaction:
   * checks request-hash conflicts, prevents duplicate concurrent sends when unclaimed, and records
   * the initial A2A `delegated` state + event together with the in-flight `command_receipts` row.
   */
  claimExternalDelegation(input: A2ADelegationGuardInput): A2AExternalDelegationClaimResult {
    const reqKey = typeof input.idempotencyKey === "string" && input.idempotencyKey.trim()
      ? input.idempotencyKey.trim()
      : undefined;
    const effectiveKey = reqKey ?? `ext:${input.callId}`;
    const requiredCaps = Array.isArray(input.requiredCapabilities)
      ? [...new Set(input.requiredCapabilities.map((c) => String(c).trim().toLowerCase()).filter(Boolean))]
      : undefined;
    const topicStr = typeof input.topic === "string" && input.topic.trim() ? input.topic.trim() : null;

    return this.store.transaction(() => {
      const parentSaved = loadLatestStoredState(this.store, input.parentTaskId);
      const maxDepth = parentSaved?.permissions?.maxDepth !== undefined
        ? Math.min(parentSaved.permissions.maxDepth, input.maxDepth ?? 3)
        : (input.maxDepth ?? 3);

      const receiptKey = `${input.parentTaskId}:${effectiveKey}`;
      const reqHash = buildDelegationRequestHash({
        parentTaskId: input.parentTaskId,
        senderBotId: input.senderBotId,
        targetBotId: input.targetBotId,
        message: input.message,
        requiredCapabilities: requiredCaps ?? [],
        maxDepth,
        topic: topicStr,
      });

      const resolveExisting = (
        receipt: { requestHash: string; result: Record<string, unknown> },
      ): A2AExternalDelegationClaimResult => {
        if (receipt.requestHash !== reqHash) {
          throw new A2AProtocolError("idempotency_conflict", "相同的委派 idempotencyKey 不可用于不同参数请求");
        }
        const existingCallId = String(receipt.result.callId ?? input.callId);
        const existingTaskId = String(receipt.result.taskId || externalTaskId(existingCallId));
        const saved = loadLatestStoredState(this.store, existingTaskId);
        const receiptStatus = String(receipt.result.status ?? saved?.status ?? "in_progress");
        const effectiveStatus = saved?.status ?? receiptStatus;
        const payload = receipt.result.payload && typeof receipt.result.payload === "object"
          ? (receipt.result.payload as Record<string, unknown>)
          : undefined;
        if (
          payload !== undefined
          || receiptStatus === "accepted"
          || receiptStatus === "delivered"
          || receiptStatus === "failed"
          || receiptStatus === "cancelled"
          || effectiveStatus === "accepted"
          || effectiveStatus === "delivered"
          || effectiveStatus === "failed"
          || effectiveStatus === "cancelled"
        ) {
          return {
            kind: "replay",
            taskId: existingTaskId,
            callId: existingCallId,
            status: saved?.status ?? receiptStatus,
            ...(payload ? { payload } : {}),
            receiptKey,
            idempotencyKey: effectiveKey,
          };
        }
        return {
          kind: "in_progress",
          taskId: existingTaskId,
          callId: existingCallId,
          status: receiptStatus === "unknown" || effectiveStatus === "blocked" ? "unknown" : "in_progress",
          receiptKey,
          idempotencyKey: effectiveKey,
        };
      };

      const existing = this.readReceipt(A2A_DELEGATE_COMMAND, receiptKey);
      if (existing) {
        return resolveExisting(existing);
      }

      if (!this.store.isExternalBot(input.targetBotId)) {
        throw new A2AProtocolError("not_found", "目标外部助手不存在或已停用");
      }

      const senderInfo = buildBotAgentRef(this.store, input.senderBotId, BOT_TEAM_LEAD_ROLE);
      const receiverInfo = buildBotAgentRef(this.store, input.targetBotId, DEFAULT_TASK_ROLE);

      const ancestry = new Set<string>(collectBotDelegationAncestry(this.store, input.parentTaskId));
      for (const entry of parentSaved?.ancestry ?? []) ancestry.add(entry);
      ancestry.add(agentIdentityKey(senderInfo.agent));

      const nextAncestry = detectA2ADelegationCycle({
        ancestry: [...ancestry],
        from: senderInfo.agent,
        to: receiverInfo.agent,
        maxDepth,
      });

      if (requiredCaps?.length) {
        checkA2APermissionCompatibility({
          currentPermissions: parentSaved?.permissions ?? {
            mode: senderInfo.mode,
            capabilities: senderInfo.agent.capabilities,
            ...(senderInfo.allowedTools ? { allowedTools: senderInfo.allowedTools } : {}),
            allowHandoff: true,
            maxDepth,
          },
          requiredCapabilities: requiredCaps,
          targetAgent: receiverInfo.agent,
          targetRole: receiverInfo.agent.role,
          targetPermissions: {
            mode: receiverInfo.mode,
            capabilities: receiverInfo.agent.capabilities,
            ...(receiverInfo.allowedTools ? { allowedTools: receiverInfo.allowedTools } : {}),
          },
        });
      }

      const tId = externalTaskId(input.callId);
      const claimed = this.tryClaimReceipt(A2A_DELEGATE_COMMAND, receiptKey, reqHash, {
        external: true,
        taskId: tId,
        callId: input.callId,
        status: "in_progress",
      });
      if (!claimed) {
        const raced = this.readReceipt(A2A_DELEGATE_COMMAND, receiptKey);
        if (!raced) {
          throw new A2AProtocolError("idempotency_conflict", "无法抢占外部委派幂等收据");
        }
        return resolveExisting(raced);
      }

      const existingState = loadLatestStoredState(this.store, tId);
      if (existingState) {
        if (isTerminalA2ATaskStatus(existingState.status) || existingState.status === "delivered") {
          return {
            kind: "replay",
            taskId: tId,
            callId: input.callId,
            status: existingState.status,
            receiptKey,
            idempotencyKey: effectiveKey,
          };
        }
        return {
          kind: "in_progress",
          taskId: tId,
          callId: input.callId,
          status: existingState.status === "blocked" ? "unknown" : "in_progress",
          receiptKey,
          idempotencyKey: effectiveKey,
        };
      }

      const rootTaskId = this.resolveRootTaskId(input.parentTaskId);
      const ts = this.clock();
      const parentTask = this.store.get("SELECT conversation_id FROM tasks WHERE id=?", input.parentTaskId);
      const state: A2AStoredState = {
        protocolVersion: A2A_PROTOCOL_VERSION,
        taskId: tId,
        parentTaskId: input.parentTaskId,
        rootTaskId,
        sourceKind: "ext_delegation",
        assignmentId: input.callId,
        sender: senderInfo.agent,
        receiver: receiverInfo.agent,
        controller: receiverInfo.agent,
        role: receiverInfo.agent.role,
        goalEnc: this.store.encrypt(input.message),
        completionCriteria: [],
        permissions: {
          mode: receiverInfo.mode,
          capabilities: receiverInfo.agent.capabilities,
          allowHandoff: false,
          maxDepth,
        },
        workspaceRef: {
          workspaceId: this.store.workspace,
          ...(parentTask?.conversation_id ? { conversationId: String(parentTask.conversation_id) } : {}),
        },
        contextSummaryRef: {
          kind: "handover",
          refId: input.callId,
          ancestry: nextAncestry,
        },
        status: "delegated",
        version: 1,
        idempotencyKey: effectiveKey,
        delegateReceiptKey: receiptKey,
        ancestry: nextAncestry,
        handoffCount: 0,
        createdAt: ts,
        updatedAt: ts,
      };
      this.saveState(state);
      this.appendEvent(
        parseA2ATaskEvent(
          {
            protocolVersion: A2A_PROTOCOL_VERSION,
            eventId: id(),
            kind: "delegated",
            taskId: tId,
            parentTaskId: input.parentTaskId,
            rootTaskId,
            assignmentId: input.callId,
            sender: senderInfo.agent,
            receiver: receiverInfo.agent,
            role: receiverInfo.agent.role,
            fromStatus: "created",
            toStatus: "delegated",
            version: 1,
            idempotencyKey: `${effectiveKey}:delegated`,
            contextSummaryRef: { kind: "handover", refId: input.callId, ancestry: nextAncestry },
            occurredAt: ts,
          },
          { allowSelfParticipant: true },
        ),
      );

      return {
        kind: "claimed",
        taskId: tId,
        callId: input.callId,
        ancestry: nextAncestry,
        ...(requiredCaps?.length ? { requiredCapabilities: requiredCaps } : {}),
        idempotencyKey: effectiveKey,
        receiptKey,
        ...(topicStr ? { topic: topicStr } : {}),
      };
    });
  }

  /**
   * Records initial A2A state, `delegated` event, and in-flight idempotency receipt BEFORE dispatching
   * an external bot delegation so concurrent or duplicate retries never trigger duplicate external sends.
   */
  recordExternalDelegationStarted(params: {
    callId: string;
    parentTaskId: string;
    senderBotId: string;
    targetBotId: string;
    message: string;
    idempotencyKey?: string;
    ancestry: string[];
    requiredCapabilities?: string[];
    maxDepth?: number;
    topic?: string;
  }): string {
    const res = this.claimExternalDelegation(params);
    if (res.kind !== "claimed") {
      throw new A2AProtocolError("idempotency_conflict", "外部委派已被占用或已提交，禁止重复发送");
    }
    return res.taskId;
  }

  /**
   * Marks an interrupted or crashed in-progress external delegation as `blocked` (`receipt=unknown`)
   * instead of falsely resolving as `succeeded`, preserving late external reply settlement.
   */
  markExternalDelegationUnknown(params: {
    callId: string;
    parentTaskId?: string;
    idempotencyKey?: string;
    reason?: string;
  }): { updated: boolean; status?: A2ATaskStatus } {
    return this.store.transaction(() => {
      const tId = externalTaskId(params.callId);
      const saved = loadLatestStoredState(this.store, tId);
      if (!saved) return { updated: false };
      if (isTerminalA2ATaskStatus(saved.status)) {
        return { updated: false, status: saved.status };
      }

      const ts = this.clock();
      let current = saved;
      if (saved.status !== "blocked") {
        const nextVersion = saved.version + 1;
        current = { ...saved, status: "blocked", version: nextVersion, updatedAt: ts };
        this.saveState(current);
        this.appendEvent(
          parseA2ATaskEvent(
            {
              protocolVersion: A2A_PROTOCOL_VERSION,
              eventId: id(),
              kind: "blocked",
              taskId: tId,
              parentTaskId: saved.parentTaskId,
              rootTaskId: saved.rootTaskId,
              assignmentId: params.callId,
              sender: saved.receiver,
              receiver: saved.sender,
              role: saved.role,
              fromStatus: saved.status,
              toStatus: "blocked",
              version: nextVersion,
              expectedVersion: saved.version,
              idempotencyKey: `${saved.idempotencyKey}:unknown:${nextVersion}`,
              reason: (params.reason ?? "外部委派执行中断，结果未知，等待外部回复或人工核对").slice(0, A2A_LIMITS.reason),
              occurredAt: ts,
            },
            { allowSelfParticipant: true },
          ),
        );
      }

      const receiptKey = saved.delegateReceiptKey
        ?? (params.parentTaskId && params.idempotencyKey
          ? `${params.parentTaskId}:${params.idempotencyKey}`
          : saved.parentTaskId
            ? `${saved.parentTaskId}:${saved.idempotencyKey}`
            : undefined);
      if (receiptKey) {
        this.store.run(
          `UPDATE command_receipts SET result_json=?
            WHERE workspace_id=? AND actor_user_id=? AND command_type=? AND idempotency_key=?`,
          JSON.stringify({
            external: true,
            taskId: tId,
            callId: params.callId,
            status: "unknown",
            recoverable: true,
            ...(params.reason ? { payload: { error: params.reason, status: "unknown" } } : {}),
          }),
          this.store.workspace,
          this.store.owner,
          A2A_DELEGATE_COMMAND,
          receiptKey,
        );
      }
      return { updated: true, status: current.status };
    });
  }

  /** Settles an external bot delegation into unified A2A events & updates its idempotency receipt. */
  settleExternalDelegation(params: {
    callId: string;
    parentTaskId?: string;
    idempotencyKey?: string;
    outcome: "succeeded" | "failed";
    result?: Record<string, unknown>;
    error?: string;
  }): void {
    this.store.transaction(() => {
      const tId = externalTaskId(params.callId);
      const saved = loadLatestStoredState(this.store, tId);
      if (!saved || isTerminalA2ATaskStatus(saved.status)) return;

      const ts = this.clock();
      let finalState = saved;

      if (params.outcome === "failed") {
        const nextVersion = saved.version + 1;
        finalState = { ...saved, status: "failed", version: nextVersion, updatedAt: ts };
        this.saveState(finalState);
        this.appendEvent(
          parseA2ATaskEvent(
            {
              protocolVersion: A2A_PROTOCOL_VERSION,
              eventId: id(),
              kind: "failed",
              taskId: tId,
              parentTaskId: saved.parentTaskId,
              rootTaskId: saved.rootTaskId,
              assignmentId: params.callId,
              sender: saved.receiver,
              receiver: saved.sender,
              role: saved.role,
              fromStatus: saved.status,
              toStatus: "failed",
              version: nextVersion,
              expectedVersion: saved.version,
              idempotencyKey: `${saved.idempotencyKey}:failed`,
              ...(params.error ? { reason: params.error.slice(0, A2A_LIMITS.reason) } : {}),
              occurredAt: ts,
            },
            { allowSelfParticipant: true },
          ),
        );
      } else {
        if (saved.status !== "delivered") {
          const deliveredVersion = saved.version + 1;
          finalState = { ...saved, status: "delivered", version: deliveredVersion, updatedAt: ts };
          this.saveState(finalState);
          this.appendEvent(
            parseA2ATaskEvent(
              {
                protocolVersion: A2A_PROTOCOL_VERSION,
                eventId: id(),
                kind: "delivered",
                taskId: tId,
                parentTaskId: saved.parentTaskId,
                rootTaskId: saved.rootTaskId,
                assignmentId: params.callId,
                sender: saved.receiver,
                receiver: saved.sender,
                role: saved.role,
                fromStatus: saved.status,
                toStatus: "delivered",
                version: deliveredVersion,
                expectedVersion: saved.version,
                idempotencyKey: `${saved.idempotencyKey}:delivered`,
                occurredAt: ts,
              },
              { allowSelfParticipant: true },
            ),
          );
        }

        if (params.result?.status === "succeeded") {
          const acceptedVersion = finalState.version + 1;
          const prevStatus = finalState.status;
          const prevVersion = finalState.version;
          finalState = { ...finalState, status: "accepted", version: acceptedVersion, updatedAt: ts };
          this.saveState(finalState);
          this.appendEvent(
            parseA2ATaskEvent(
              {
                protocolVersion: A2A_PROTOCOL_VERSION,
                eventId: id(),
                kind: "accepted",
                scope: "completion",
                taskId: tId,
                parentTaskId: saved.parentTaskId,
                rootTaskId: saved.rootTaskId,
                assignmentId: params.callId,
                sender: saved.receiver,
                receiver: saved.sender,
                role: saved.role,
                fromStatus: prevStatus,
                toStatus: "accepted",
                version: acceptedVersion,
                expectedVersion: prevVersion,
                idempotencyKey: `${saved.idempotencyKey}:accepted`,
                occurredAt: ts,
              },
              { allowSelfParticipant: true },
            ),
          );
        }
      }

      const receiptKey = saved.delegateReceiptKey
        ?? (params.parentTaskId && params.idempotencyKey
          ? `${params.parentTaskId}:${params.idempotencyKey}`
          : saved.parentTaskId
            ? `${saved.parentTaskId}:${saved.idempotencyKey}`
            : undefined);
      if (receiptKey) {
        const payload = params.outcome === "failed"
          ? { error: params.error ?? "发送到外部助手失败" }
          : (params.result ?? {});
        this.store.run(
          `UPDATE command_receipts SET result_json=?
            WHERE workspace_id=? AND actor_user_id=? AND command_type=? AND idempotency_key=?`,
          JSON.stringify({
            external: true,
            taskId: tId,
            callId: params.callId,
            status: finalState.status,
            payload,
          }),
          this.store.workspace,
          this.store.owner,
          A2A_DELEGATE_COMMAND,
          receiptKey,
        );
      }
    });
  }

  /**
   * Fenced settlement for Bot-to-Bot delegations: rejects late settlements for handed-off or
   * version-mismatched assignments and handles exact replays idempotently.
   */
  settleBotDelegation(params: {
    linkId: string;
    assignmentId?: string;
    expectedVersion?: number;
    outcome: "succeeded" | "failed" | "cancelled";
    resultJson: string;
  }): { applied: boolean; idempotent?: boolean; reason?: string; link?: Row } {
    const link = this.store.get("SELECT * FROM a2a_messages WHERE id=?", params.linkId);
    if (!link) {
      return { applied: false, reason: "not_found" };
    }

    const childTaskId = String(link.child_task_id);
    const saved = loadLatestStoredState(this.store, childTaskId);
    const callId = String(link.call_id);

    if (
      saved?.handedOffFromCallId === callId
      || (params.assignmentId && saved?.supersededAssignments?.includes(params.assignmentId))
      || saved?.supersededAssignments?.includes(callId)
    ) {
      return { applied: false, reason: "stale_assignment", link };
    }
    if (params.assignmentId && saved?.assignmentId && params.assignmentId !== saved.assignmentId) {
      return { applied: false, reason: "stale_assignment", link };
    }

    const childTask = this.store.get("SELECT version FROM tasks WHERE id=?", childTaskId);
    const currentVersion = Math.max(1, Number(childTask?.version ?? 1), Number(saved?.version ?? 1));
    if (params.expectedVersion !== undefined && params.expectedVersion !== currentVersion) {
      return { applied: false, reason: "version_conflict", link };
    }

    if (link.status === "succeeded" || link.status === "failed" || link.status === "cancelled") {
      if (link.status === params.outcome) {
        return { applied: false, idempotent: true, link };
      }
      return { applied: false, reason: "task_settled", link };
    }

    const ts = this.clock();
    const updated = this.store.run(
      "UPDATE a2a_messages SET status=?, result=?, finished_at=? WHERE id=? AND status IN (?, ?)",
      params.outcome,
      params.resultJson,
      ts,
      link.id,
      "queued",
      "running",
    ).changes;
    if (updated === 0) {
      return { applied: false, reason: "task_settled", link };
    }

    const env = mapBotDelegationToA2AEnvelope(this.store, link);
    const toStatus: A2ATaskStatus = params.outcome === "succeeded" ? "accepted" : params.outcome;
    const eventKind: A2ATaskEventKind = params.outcome === "succeeded" ? "accepted" : params.outcome;
    const fromStatus = saved?.status ?? "delegated";
    const nextVersion = currentVersion + 1;

    this.saveState({
      ...(saved ?? this.stateFromEnvelope(env, "bot_delegation", env.receiver)),
      status: toStatus,
      version: nextVersion,
      updatedAt: ts,
    });
    this.appendEvent(
      parseA2ATaskEvent(
        {
          protocolVersion: A2A_PROTOCOL_VERSION,
          eventId: id(),
          kind: eventKind,
          ...(eventKind === "accepted" ? { scope: "completion" as const } : {}),
          taskId: env.taskId,
          parentTaskId: env.parentTaskId,
          rootTaskId: env.rootTaskId,
          ...(env.assignmentId ? { assignmentId: env.assignmentId } : {}),
          sender: env.receiver,
          receiver: env.sender,
          role: env.role,
          fromStatus,
          toStatus,
          version: nextVersion,
          expectedVersion: currentVersion,
          idempotencyKey: `settle:${callId}:${params.outcome}`,
          occurredAt: ts,
        },
        { allowSelfParticipant: true },
      ),
    );
    return { applied: true, link: this.store.get("SELECT * FROM a2a_messages WHERE id=?", link.id)! };
  }

  /** Records A2A lineage and `delegated` event when a Bot dispatches work to a Lead CLI session. */
  recordBotDispatchCreated(params: {
    dispatchId: string;
    botId: string;
    sessionKey: string;
    parentTaskId?: string | null;
    title: string;
    criteria: string[];
    conversationId?: string | null;
    createdAt: number;
  }): void {
    const tId = dispatchTaskId(params.dispatchId);
    const parentTaskId = params.parentTaskId?.trim() || null;
    const rootTaskId = parentTaskId ? this.resolveRootTaskId(parentTaskId) : tId;
    const sender = buildBotAgentRef(this.store, params.botId, BOT_TEAM_LEAD_ROLE).agent;
    const receiver = buildLeadAgentRef(params.sessionKey);
    const ancestry = [agentIdentityKey(sender)];
    const permissions: A2APermissionScope = {
      mode: "default",
      capabilities: deriveRoleCapabilities(BOT_TEAM_LEAD_ROLE, "default"),
      allowHandoff: true,
      maxDepth: A2A_LIMITS.maxDepth,
    };

    const state: A2AStoredState = {
      protocolVersion: A2A_PROTOCOL_VERSION,
      taskId: tId,
      parentTaskId,
      rootTaskId,
      sourceKind: "bot_dispatch",
      dispatchId: params.dispatchId,
      sender,
      receiver,
      controller: receiver,
      role: BOT_TEAM_LEAD_ROLE,
      goalEnc: params.title ? this.store.encrypt(params.title) : undefined,
      completionCriteria: params.criteria.slice(0, A2A_LIMITS.criteriaMax),
      permissions,
      workspaceRef: {
        workspaceId: this.store.workspace,
        ...(receiver.deviceId ? { deviceId: receiver.deviceId } : {}),
        ...(params.conversationId ? { conversationId: params.conversationId } : {}),
      },
      contextSummaryRef: {
        kind: "handover",
        refId: params.dispatchId,
        ancestry,
      },
      status: "delegated",
      version: 1,
      idempotencyKey: `dispatch:${params.dispatchId}:v1`,
      ancestry,
      handoffCount: 0,
      createdAt: params.createdAt,
      updatedAt: params.createdAt,
    };
    this.saveState(state);
    this.appendEvent(
      parseA2ATaskEvent(
        {
          protocolVersion: A2A_PROTOCOL_VERSION,
          eventId: id(),
          kind: "delegated",
          taskId: tId,
          parentTaskId,
          rootTaskId,
          dispatchId: params.dispatchId,
          sender,
          receiver,
          role: BOT_TEAM_LEAD_ROLE,
          fromStatus: "created",
          toStatus: "delegated",
          version: 1,
          idempotencyKey: `dispatch:${params.dispatchId}:delegated`,
          contextSummaryRef: { kind: "handover", refId: params.dispatchId, ancestry },
          occurredAt: params.createdAt,
        },
        { allowSelfParticipant: true },
      ),
    );
  }

  /**
   * Records validated lifecycle transitions for Bot->Lead dispatches
   * (`review`, `rework`, `needs_user`, `accepted`, `cancelled`), enforcing transactional
   * `command_receipts` idempotency and monotonic `current + 1` version progression.
   */
  recordBotDispatchTransition(params: {
    dispatchId: string;
    kind: A2ATaskEventKind;
    toStatus: A2ATaskStatus;
    scope?: "intake" | "completion";
    idempotencyKey: string;
    reason?: string;
    bumpVersion?: boolean;
    expectedVersion?: number;
    fromStatusHint?: A2ATaskStatus;
  }): { idempotent: boolean; version: number; event?: A2ATaskEvent } | undefined {
    const tId = dispatchTaskId(params.dispatchId);
    const idempotencyKey = String(params.idempotencyKey ?? "").trim();
    if (!idempotencyKey) {
      throw new A2AProtocolError("invalid_envelope", "recordBotDispatchTransition 必须提供非空 idempotencyKey");
    }
    const reason = params.reason ? params.reason.slice(0, A2A_LIMITS.reason) : undefined;
    const receiptKey = `${tId}:${idempotencyKey}`;
    const reqHash = hash(
      canonical({
        protocolVersion: A2A_PROTOCOL_VERSION,
        sourceKind: "bot_dispatch",
        taskId: tId,
        dispatchId: params.dispatchId,
        kind: params.kind,
        scope: params.scope ?? null,
        toStatus: params.toStatus,
        reason: reason ?? null,
        expectedVersion: params.expectedVersion ?? null,
        bumpVersion: params.bumpVersion ?? null,
        fromStatusHint: params.fromStatusHint ?? null,
      }),
    );

    return this.store.transaction(() => {
      const receipt = this.readReceipt(A2A_TRANSITION_COMMAND, receiptKey);
      if (receipt) {
        if (receipt.requestHash !== reqHash) {
          throw new A2AProtocolError("idempotency_conflict", "相同的状态转移 idempotencyKey 不可提交不同参数");
        }
        return {
          idempotent: true,
          version: Number(receipt.result.version ?? 1),
          ...(receipt.result.event ? { event: receipt.result.event as A2ATaskEvent } : {}),
        };
      }

      const row = this.store.get("SELECT * FROM bot_cli_dispatches WHERE id=?", params.dispatchId);
      if (!row) return undefined;
      const saved = loadLatestStoredState(this.store, tId);
      const env = mapBotDispatchToA2AEnvelope(this.store, row);
      const currentVersion = saved ? saved.version : env.version;
      const currentStatus = saved ? saved.status : (params.fromStatusHint ?? env.status);

      if (params.expectedVersion !== undefined) {
        if (
          typeof params.expectedVersion !== "number"
          || !Number.isSafeInteger(params.expectedVersion)
          || params.expectedVersion < 1
        ) {
          throw new A2AProtocolError("version_conflict", "expectedVersion 无效");
        }
        if (params.expectedVersion !== currentVersion) {
          throw new A2AProtocolError(
            "version_conflict",
            `派活任务版本冲突：期望 v${params.expectedVersion}，当前为 v${currentVersion}`,
          );
        }
      }

      if (isTerminalA2ATaskStatus(currentStatus) || !canTransitionA2ATaskStatus(currentStatus, params.toStatus)) {
        throw new A2AProtocolError(
          "invalid_transition",
          `派活任务 ${tId} 不能从 ${currentStatus} 迁移到 ${params.toStatus}`,
        );
      }

      const ts = this.clock();
      const nextVersion = currentVersion + 1;
      const event = parseA2ATaskEvent(
        {
          protocolVersion: A2A_PROTOCOL_VERSION,
          eventId: id(),
          kind: params.kind,
          ...(params.scope ? { scope: params.scope } : {}),
          taskId: env.taskId,
          parentTaskId: env.parentTaskId,
          rootTaskId: env.rootTaskId,
          dispatchId: params.dispatchId,
          sender: env.sender,
          receiver: env.receiver,
          role: env.role,
          fromStatus: currentStatus,
          toStatus: params.toStatus,
          version: nextVersion,
          expectedVersion: currentVersion,
          idempotencyKey,
          ...(reason ? { reason } : {}),
          occurredAt: ts,
        },
        { allowSelfParticipant: true },
      );

      const nextState: A2AStoredState = {
        ...(saved ?? this.stateFromEnvelope(env, "bot_dispatch", env.receiver)),
        status: params.toStatus,
        version: nextVersion,
        updatedAt: ts,
      };
      this.saveState(nextState);
      this.appendEvent(event);
      this.writeReceipt(A2A_TRANSITION_COMMAND, receiptKey, reqHash, {
        idempotent: false,
        version: nextVersion,
        event,
      });
      return { idempotent: false, version: nextVersion, event };
    });
  }

  /** Builds unified `A2ATaskLaunchMeta` when a Lead agent starts/assigns a Team worker task. */
  buildTeamTaskLaunchMeta(params: {
    taskId: string;
    runId: string;
    leadKey: string;
    workerId: string;
    workerName: string;
    engine: CliEngine;
    deviceId: string;
    role?: string;
    permissions: CliPermissionMode | string;
    upstreamDispatchId?: string;
    callRequestId?: string;
  }): A2ATaskLaunchMeta {
    const parentTaskId = params.upstreamDispatchId ? dispatchTaskId(params.upstreamDispatchId) : null;
    const upstreamState = parentTaskId ? loadLatestStoredState(this.store, parentTaskId) : undefined;
    const rootTaskId = upstreamState?.rootTaskId
      ?? (parentTaskId ? this.resolveRootTaskId(parentTaskId) : params.taskId);

    const role = params.role?.trim() || DEFAULT_WORKER_ROLE;
    const mode = toA2APermissionMode(params.permissions);
    const sender = upstreamState?.controller ?? buildLeadAgentRef(params.leadKey);
    const receiver: A2AAgentRef = {
      kind: "worker",
      id: params.workerId,
      role,
      label: params.workerName,
      engine: params.engine,
      deviceId: params.deviceId,
      capabilities: deriveRoleCapabilities(role, mode),
    };
    const baseAncestry = upstreamState?.ancestry ?? [];
    const senderKey = agentIdentityKey(sender);
    const ancestry = baseAncestry.includes(senderKey) ? baseAncestry : [...baseAncestry, senderKey];

    return {
      protocolVersion: A2A_PROTOCOL_VERSION,
      parentTaskId,
      rootTaskId,
      ...(params.upstreamDispatchId ? { dispatchId: params.upstreamDispatchId } : {}),
      version: 1,
      idempotencyKey: params.callRequestId ? `team:${params.callRequestId}` : `team:${params.taskId}`,
      role,
      sender,
      receiver,
      controller: sender,
      ancestry,
      permissions: {
        mode,
        capabilities: receiver.capabilities,
        allowHandoff: true,
        maxDepth: A2A_LIMITS.maxDepth,
      },
      contextSummaryRef: {
        kind: "handover",
        refId: params.upstreamDispatchId ?? params.taskId,
        ancestry,
      },
      handoffCount: 0,
    };
  }

  /** Persists initial unified A2A state and `created`/`delegated` event for a `cli_team_tasks` row. */
  recordTeamTaskStarted(taskId: string): void {
    const env = mapTeamAssignmentToA2AEnvelope(this.store, taskId);
    const task = this.store.get("SELECT run_id, created_at FROM cli_team_tasks WHERE id=?", taskId);
    if (!task) return;
    const saved = loadLatestStoredState(this.store, taskId);
    if (saved) return;
    const launch = parseJsonObject<Record<string, unknown>>(
      this.store.get("SELECT launch_json FROM cli_team_tasks WHERE id=?", taskId)?.launch_json,
    );
    const launchA2a = launch?.a2a as Partial<A2ATaskLaunchMeta> | undefined;
    const controller = launchA2a?.controller ?? env.sender;
    const initStatus: A2ATaskStatus = env.status === "in_progress" ? "delegated" : env.status === "created" ? "created" : "delegated";
    this.saveState({
      ...this.stateFromEnvelope(env, "team_task", controller),
      status: initStatus,
    });
    this.appendEvent(
      parseA2ATaskEvent(
        {
          protocolVersion: A2A_PROTOCOL_VERSION,
          eventId: id(),
          kind: initStatus === "created" ? "created" : "delegated",
          taskId: env.taskId,
          parentTaskId: env.parentTaskId,
          rootTaskId: env.rootTaskId,
          ...(env.assignmentId ? { assignmentId: env.assignmentId } : {}),
          ...(env.dispatchId ? { dispatchId: env.dispatchId } : {}),
          ...(env.runId ? { runId: env.runId } : {}),
          sender: env.sender,
          receiver: env.receiver,
          role: env.role,
          ...(initStatus === "delegated" ? { fromStatus: "created" as const } : {}),
          toStatus: initStatus,
          version: env.version,
          idempotencyKey: `${env.idempotencyKey}:start`,
          contextSummaryRef: env.contextSummaryRef,
          occurredAt: Number(task.created_at ?? this.clock()),
        },
        { allowSelfParticipant: true },
      ),
    );
  }

  private validateTeamAssignmentBinding(input: {
    task: Row | undefined;
    workerId: string;
    workerName: string;
    assignmentId?: unknown;
    hasReviewGate: boolean;
    requireExplicitOnMultiRound: boolean;
    missingAssignmentMessage: string;
    supersededMessage: string;
    transferredMessage: string;
    mismatchMessage: string;
  }):
    | { ok: true; assignmentId: string; version: number; requiresExplicitAssignment: boolean }
    | { ok: false; code: A2AProtocolError["code"]; message: string } {
    if (!input.task) {
      return { ok: false, code: "stale_assignment", message: input.missingAssignmentMessage };
    }
    const taskId = String(input.task.id);
    const currentAssignmentId = typeof input.task.assignment_id === "string" ? input.task.assignment_id.trim() : "";
    if (!currentAssignmentId) {
      return { ok: false, code: "stale_assignment", message: input.missingAssignmentMessage };
    }

    const saved = loadLatestStoredState(this.store, taskId);
    const launch = parseJsonObject<Record<string, unknown>>(input.task.launch_json);
    const launchA2a = launch?.a2a as Partial<A2ATaskLaunchMeta> | undefined;
    const currentVersion = saved ? saved.version : Math.max(1, Number(input.task.rounds ?? 1), Number(launchA2a?.version ?? 1));

    const requestedAssignmentId = typeof input.assignmentId === "string" ? input.assignmentId.trim() : undefined;
    if (input.assignmentId !== undefined && !requestedAssignmentId) {
      return { ok: false, code: "stale_assignment", message: input.mismatchMessage };
    }

    if (
      requestedAssignmentId
      && (saved?.supersededAssignments?.includes(requestedAssignmentId)
        || launchA2a?.supersededAssignments?.includes(requestedAssignmentId))
    ) {
      return { ok: false, code: "stale_assignment", message: input.supersededMessage };
    }

    if (
      saved?.receiver
      && saved.receiver.id !== input.workerId
      && saved.receiver.label !== input.workerName
      && saved.receiver.kind === "worker"
    ) {
      return { ok: false, code: "stale_assignment", message: input.transferredMessage };
    }

    const requiresExplicitAssignment =
      input.hasReviewGate
      || Number(input.task.rounds ?? 1) > 1
      || (launchA2a?.handoffCount ?? 0) > 0
      || (saved?.handoffCount ?? 0) > 0
      || (launchA2a?.supersededAssignments?.length ?? 0) > 0
      || (saved?.supersededAssignments?.length ?? 0) > 0;

    if (
      ((input.requireExplicitOnMultiRound && requiresExplicitAssignment) || input.assignmentId !== undefined)
      && requestedAssignmentId !== currentAssignmentId
    ) {
      return { ok: false, code: "stale_assignment", message: input.mismatchMessage };
    }

    return { ok: true, assignmentId: currentAssignmentId, version: currentVersion, requiresExplicitAssignment };
  }

  /**
   * Guards Team worker `ask` / `escalate` / `note` calls against ended dispatches,
   * superseded/wrong assignmentId values, and missing assignmentId on follow-up/review/handoff.
   */
  guardTeamWorkerAction(input: A2ATeamWorkerActionGuardInput): A2ATeamWorkerActionGuardResult {
    const binding = this.validateTeamAssignmentBinding({
      task: input.task,
      workerId: input.workerId,
      workerName: input.workerName,
      assignmentId: input.assignmentId,
      hasReviewGate: input.hasReviewGate,
      requireExplicitOnMultiRound: true,
      missingAssignmentMessage: "没有找到进行中的指派",
      supersededMessage: "该指派已被转派或替换，禁止用旧 assignmentId 提交操作",
      transferredMessage: "当前任务已转派给其他执行 Agent，原指派不能继续操作",
      mismatchMessage: "指派编号缺失或已过期，请核对 nex task，禁止用旧编号提交操作",
    });
    if (!binding.ok) {
      return { action: "reject", code: binding.code, message: binding.message };
    }
    const taskStatus = String(input.task?.status ?? "");
    if (taskStatus === "cancelled" || taskStatus === "blocked") {
      return { action: "reject", code: "stale_assignment", message: "当前任务已取消或阻塞，请勿继续操作" };
    }
    const assignmentStatus = String(input.task?.assignment_status ?? "");
    if (assignmentStatus !== "running") {
      return {
        action: "reject",
        code: "stale_assignment",
        message: "该指派已结束",
      };
    }
    return {
      action: "allow",
      assignmentId: binding.assignmentId,
      version: binding.version,
      requiresExplicitAssignment: binding.requiresExplicitAssignment,
    };
  }

  /**
   * Guards `nex report` against stale assignments, handed-off tasks, missing assignmentIds after handoff/reopen,
   * version mismatches, and conflicting replays.
   */
  guardTeamReport(input: A2ATeamReportGuardInput): A2ATeamReportGuardResult {
    const binding = this.validateTeamAssignmentBinding({
      task: input.task,
      workerId: input.workerId,
      workerName: input.workerName,
      assignmentId: input.assignmentId,
      hasReviewGate: input.hasReviewGate,
      requireExplicitOnMultiRound: true,
      missingAssignmentMessage: "没有找到待汇报的指派",
      supersededMessage: "该指派已被转派或替换，禁止用旧 assignmentId 提交迟到汇报",
      transferredMessage: "当前任务已转派给其他执行 Agent，原指派不能再提交汇报",
      mismatchMessage: "指派编号缺失或已过期，请核对 nex task，禁止用新编号补交旧报告",
    });
    if (!binding.ok) {
      return { action: "reject", code: binding.code, message: binding.message };
    }
    const currentAssignmentId = binding.assignmentId;
    const currentVersion = binding.version;

    if (input.expectedVersion !== undefined) {
      if (typeof input.expectedVersion !== "number" || !Number.isSafeInteger(input.expectedVersion) || input.expectedVersion < 1) {
        return { action: "reject", code: "version_conflict", message: "任务版本号格式无效" };
      }
      if (input.expectedVersion !== currentVersion) {
        return {
          action: "reject",
          code: "version_conflict",
          message: `任务版本已变更为 v${currentVersion}，拒绝旧版本（v${input.expectedVersion}）提交`,
        };
      }
    }

    const assignmentStatus = String(input.task.assignment_status ?? "");
    if (assignmentStatus === "reported") {
      const priorOutcome = typeof input.priorResult?.outcome === "string"
        ? input.priorResult.outcome.trim().toLowerCase()
        : undefined;
      const priorVerdict = typeof input.priorResult?.verdict === "string" && input.priorResult.verdict.trim()
        ? input.priorResult.verdict.trim().toLowerCase()
        : undefined;
      const currentVerdict = typeof input.verdict === "string"
        ? (input.verdict.trim().toLowerCase() || "__invalid__")
        : (input.verdict !== undefined && input.verdict !== null ? "__invalid__" : undefined);
      const sameOutcome = !priorOutcome || priorOutcome === input.outcome;
      const sameVerdict = !input.priorResult ? true : priorVerdict === currentVerdict;
      if (sameOutcome && sameVerdict) {
        return { action: "idempotent", assignmentId: currentAssignmentId, version: currentVersion };
      }
      return {
        action: "reject",
        code: "idempotency_conflict",
        message: "该指派已提交过不同结论的汇报，不能以新结果覆盖已结算记录",
      };
    }

    if (assignmentStatus !== "running" && assignmentStatus !== "starting") {
      return {
        action: "reject",
        code: "stale_assignment",
        message: `当前指派状态为 ${assignmentStatus}，无法提交汇报`,
      };
    }

    return { action: "allow", assignmentId: currentAssignmentId, version: currentVersion };
  }

  /**
   * Appends strictly validated A2A lifecycle event for a Team worker/review transition,
   * enforcing transactional `command_receipts` idempotency and monotonic `current + 1` versioning.
   */
  recordTeamTaskTransition(params: {
    taskId: string;
    kind: A2ATaskEventKind;
    toStatus: A2ATaskStatus;
    scope?: "intake" | "completion";
    assignmentId?: string;
    idempotencyKey: string;
    reason?: string;
    bumpVersion?: boolean;
    expectedVersion?: number;
    fromStatusHint?: A2ATaskStatus;
  }): { idempotent: boolean; version: number; event?: A2ATaskEvent } {
    const idempotencyKey = String(params.idempotencyKey ?? "").trim();
    if (!idempotencyKey) {
      throw new A2AProtocolError("invalid_envelope", "recordTeamTaskTransition 必须提供非空 idempotencyKey");
    }
    const reason = params.reason ? params.reason.slice(0, A2A_LIMITS.reason) : undefined;
    const assignmentIdParam = typeof params.assignmentId === "string" && params.assignmentId.trim()
      ? params.assignmentId.trim()
      : undefined;
    const receiptKey = `${params.taskId}:${idempotencyKey}`;
    const reqHash = hash(
      canonical({
        protocolVersion: A2A_PROTOCOL_VERSION,
        sourceKind: "team_task",
        taskId: params.taskId,
        kind: params.kind,
        scope: params.scope ?? null,
        assignmentId: assignmentIdParam ?? null,
        toStatus: params.toStatus,
        reason: reason ?? null,
        expectedVersion: params.expectedVersion ?? null,
        bumpVersion: params.bumpVersion ?? null,
        fromStatusHint: params.fromStatusHint ?? null,
      }),
    );

    return this.store.transaction(() => {
      const receipt = this.readReceipt(A2A_TRANSITION_COMMAND, receiptKey);
      if (receipt) {
        if (receipt.requestHash !== reqHash) {
          throw new A2AProtocolError("idempotency_conflict", "相同的协作状态转移 idempotencyKey 不可提交不同参数");
        }
        return {
          idempotent: true,
          version: Number(receipt.result.version ?? 1),
          ...(receipt.result.event ? { event: receipt.result.event as A2ATaskEvent } : {}),
        };
      }

      const env = mapTeamAssignmentToA2AEnvelope(this.store, params.taskId);
      const saved = loadLatestStoredState(this.store, params.taskId);
      const currentVersion = saved ? saved.version : env.version;
      const currentStatus = saved ? saved.status : (params.fromStatusHint ?? env.status);

      if (params.expectedVersion !== undefined) {
        if (
          typeof params.expectedVersion !== "number"
          || !Number.isSafeInteger(params.expectedVersion)
          || params.expectedVersion < 1
        ) {
          throw new A2AProtocolError("version_conflict", "expectedVersion 无效");
        }
        if (params.expectedVersion !== currentVersion) {
          throw new A2AProtocolError(
            "version_conflict",
            `协作任务版本冲突：期望 v${params.expectedVersion}，当前为 v${currentVersion}`,
          );
        }
      }

      if (isTerminalA2ATaskStatus(currentStatus) || !canTransitionA2ATaskStatus(currentStatus, params.toStatus)) {
        throw new A2AProtocolError(
          "invalid_transition",
          `协作任务 ${params.taskId} 不能从 ${currentStatus} 迁移到 ${params.toStatus}`,
        );
      }

      const ts = this.clock();
      const nextVersion = currentVersion + 1;
      const nextAssignmentId = assignmentIdParam ?? saved?.assignmentId ?? env.assignmentId;
      const event = parseA2ATaskEvent(
        {
          protocolVersion: A2A_PROTOCOL_VERSION,
          eventId: id(),
          kind: params.kind,
          ...(params.scope ? { scope: params.scope } : {}),
          taskId: env.taskId,
          parentTaskId: env.parentTaskId,
          rootTaskId: env.rootTaskId,
          ...(nextAssignmentId ? { assignmentId: nextAssignmentId } : {}),
          ...(env.dispatchId ? { dispatchId: env.dispatchId } : {}),
          ...(env.runId ? { runId: env.runId } : {}),
          sender: env.receiver,
          receiver: env.sender,
          role: env.role,
          fromStatus: currentStatus,
          toStatus: params.toStatus,
          version: nextVersion,
          expectedVersion: currentVersion,
          idempotencyKey,
          ...(reason ? { reason } : {}),
          occurredAt: ts,
        },
        { allowSelfParticipant: true },
      );

      const superseded = new Set(saved?.supersededAssignments ?? []);
      if (assignmentIdParam && saved?.assignmentId && assignmentIdParam !== saved.assignmentId) {
        superseded.add(saved.assignmentId);
      }

      const baseState = saved ?? this.stateFromEnvelope(env, "team_task", env.sender);
      this.saveState({
        ...baseState,
        ...(nextAssignmentId ? { assignmentId: nextAssignmentId } : {}),
        ...(superseded.size ? { supersededAssignments: [...superseded] } : {}),
        status: params.toStatus,
        version: nextVersion,
        updatedAt: ts,
      });
      this.appendEvent(event);
      this.writeReceipt(A2A_TRANSITION_COMMAND, receiptKey, reqHash, {
        idempotent: false,
        version: nextVersion,
        event,
      });
      return { idempotent: false, version: nextVersion, event };
    });
  }

  /**
   * Appends a strictly validated A2A lifecycle event for an existing task, enforcing idempotency,
   * mandatory `expectedVersion`, sequential `version === current + 1`, and legal `fromStatus -> toStatus`.
   */
  recordEvent(rawEvent: unknown): { event: A2ATaskEvent; idempotent: boolean; envelope: A2ATaskEnvelope } {
    const parsed = parseA2ATaskEvent(rawEvent);
    return this.store.transaction(() => {
      const receiptKey = `${parsed.taskId}:${parsed.idempotencyKey}`;
      const reqHash = hash(
        canonical({
          protocolVersion: parsed.protocolVersion,
          taskId: parsed.taskId,
          parentTaskId: parsed.parentTaskId ?? null,
          rootTaskId: parsed.rootTaskId,
          kind: parsed.kind,
          scope: parsed.scope ?? null,
          assignmentId: parsed.assignmentId ?? null,
          dispatchId: parsed.dispatchId ?? null,
          runId: parsed.runId ?? null,
          sender: parsed.sender,
          receiver: parsed.receiver,
          role: parsed.role,
          fromStatus: parsed.fromStatus ?? null,
          toStatus: parsed.toStatus,
          version: parsed.version,
          expectedVersion: parsed.expectedVersion ?? null,
          contextSummaryRef: parsed.contextSummaryRef ?? null,
          summary: parsed.summary ?? null,
          reason: parsed.reason ?? null,
          occurredAt: parsed.occurredAt,
        }),
      );
      const receipt = this.readReceipt(A2A_EVENT_COMMAND, receiptKey);
      if (receipt) {
        if (receipt.requestHash !== reqHash) {
          throw new A2AProtocolError("idempotency_conflict", "相同的事件 idempotencyKey 不可提交不同内容");
        }
        return {
          event: receipt.result.event as A2ATaskEvent,
          idempotent: true,
          envelope: this.resolveEnvelope(parsed.taskId),
        };
      }

      const env = this.resolveEnvelope(parsed.taskId);
      const saved = loadLatestStoredState(this.store, parsed.taskId);

      const allowedParticipants: A2AAgentRef[] = [env.sender, env.receiver];
      if (saved?.controller && !allowedParticipants.some((p) => sameAgentRef(p, saved.controller))) {
        allowedParticipants.push(saved.controller);
      }
      const isPermittedParticipant = (candidate: A2AAgentRef): boolean =>
        allowedParticipants.some(
          (allowed) =>
            sameAgentRef(allowed, candidate)
            && (!allowed.sessionKey || !candidate.sessionKey || allowed.sessionKey === candidate.sessionKey),
        );
      if (!isPermittedParticipant(parsed.sender) || !isPermittedParticipant(parsed.receiver)) {
        throw new A2AProtocolError(
          "not_owner",
          `事件参与者（${agentIdentityKey(parsed.sender)} -> ${agentIdentityKey(parsed.receiver)}）不是任务 ${parsed.taskId} 的允许参与者`,
        );
      }

      if (parsed.assignmentId && saved?.supersededAssignments?.includes(parsed.assignmentId)) {
        throw new A2AProtocolError("stale_assignment", `指派 ${parsed.assignmentId} 已过期，拒绝事件提交`);
      }
      const activeAssignmentId = env.assignmentId ?? saved?.assignmentId;
      if (!isTerminalA2ATaskStatus(env.status) && activeAssignmentId) {
        if (!parsed.assignmentId) {
          throw new A2AProtocolError("stale_assignment", `任务 ${parsed.taskId} 存在活动指派 ${activeAssignmentId}，必须提供 assignmentId`);
        }
        if (parsed.assignmentId !== activeAssignmentId) {
          throw new A2AProtocolError("stale_assignment", `指派编号 ${parsed.assignmentId} 与当前指派 ${activeAssignmentId} 不一致`);
        }
      } else if (parsed.assignmentId && activeAssignmentId && parsed.assignmentId !== activeAssignmentId) {
        throw new A2AProtocolError("stale_assignment", `指派编号 ${parsed.assignmentId} 与当前指派 ${activeAssignmentId} 不一致`);
      }
      if (parsed.expectedVersion === undefined) {
        throw new A2AProtocolError("version_conflict", "recordEvent 必须显式提供 expectedVersion");
      }
      if (parsed.expectedVersion !== env.version) {
        throw new A2AProtocolError(
          "version_conflict",
          `任务版本不匹配：期望 v${parsed.expectedVersion}，当前为 v${env.version}`,
        );
      }
      if (parsed.version !== env.version + 1) {
        throw new A2AProtocolError(
          "version_conflict",
          `事件版本号必须为 current+1（期望 v${env.version + 1}，收到 v${parsed.version}）`,
        );
      }
      if (isTerminalA2ATaskStatus(env.status)) {
        throw new A2AProtocolError("task_settled", `任务已处于终态 ${env.status}，不接受新事件`);
      }
      if (parsed.fromStatus !== undefined && parsed.fromStatus !== env.status) {
        throw new A2AProtocolError(
          "invalid_transition",
          `事件起始状态 fromStatus（${parsed.fromStatus}）与任务当前状态（${env.status}）不一致`,
        );
      }
      if (!canTransitionA2ATaskStatus(env.status, parsed.toStatus)) {
        throw new A2AProtocolError(
          "invalid_transition",
          `任务状态不能从 ${env.status} 迁移到 ${parsed.toStatus}`,
        );
      }
      if (!isValidEventStatusPair(parsed.kind, parsed.toStatus, parsed.scope)) {
        throw new A2AProtocolError("invalid_transition", `事件 ${parsed.kind} 不能映射到状态 ${parsed.toStatus}`);
      }

      const ts = parsed.occurredAt || this.clock();
      const nextVersion = env.version + 1;
      const recorded: A2ATaskEvent = {
        ...parsed,
        parentTaskId: env.parentTaskId,
        rootTaskId: env.rootTaskId,
        fromStatus: env.status,
        version: nextVersion,
        occurredAt: ts,
      };
      const baseState = saved ?? this.stateFromEnvelope(env, this.detectSourceKind(parsed.taskId), env.receiver);
      this.saveState({
        ...baseState,
        role: parsed.role,
        status: parsed.toStatus,
        version: nextVersion,
        ...(parsed.contextSummaryRef !== undefined
          ? { contextSummaryRef: stripContextForAudit(this.store, parsed.contextSummaryRef) }
          : {}),
        updatedAt: ts,
      });
      this.appendEvent(recorded);

      const updatedEnv = this.resolveEnvelope(parsed.taskId);
      this.writeReceipt(A2A_EVENT_COMMAND, receiptKey, reqHash, { event: recorded });
      return { event: recorded, idempotent: false, envelope: updatedEnv };
    });
  }

  /**
   * Core task-level handoff service: lets the current authenticated controller hand a task off to another
   * verified controller or execution agent using explicit `targetRole` + `requiredCapabilities`,
   * preserving lineage (`parentTaskId`/`rootTaskId`), permissions, context, and optimistic version.
   */
  handoff(rawRequest: unknown): A2AHandoffResult {
    const req: A2ATaskHandoffRequest = parseA2ATaskHandoffRequest(rawRequest);
    const receiptKey = `${req.taskId}:${req.idempotencyKey}`;
    const reqHash = hash(
      canonical({
        protocolVersion: req.protocolVersion,
        taskId: req.taskId,
        expectedVersion: req.expectedVersion,
        from: req.from,
        to: req.to,
        targetRole: req.targetRole,
        requiredCapabilities: req.requiredCapabilities,
        requiredPermissions: req.requiredPermissions ?? null,
        goal: req.goal ?? null,
        completionCriteria: req.completionCriteria ?? null,
        contextSummaryRef: req.contextSummaryRef ?? null,
        reason: req.reason ?? null,
      }),
    );

    return this.store.transaction(() => {
      const receipt = this.readReceipt(A2A_HANDOFF_COMMAND, receiptKey);
      if (receipt) {
        if (receipt.requestHash !== reqHash) {
          throw new A2AProtocolError("idempotency_conflict", "相同的 handoff idempotencyKey 不可用于不同参数请求");
        }
        return {
          ...(receipt.result as unknown as Omit<A2AHandoffResult, "idempotent">),
          idempotent: true,
        };
      }

      const env = this.resolveEnvelope(req.taskId);
      const sourceKind = this.detectSourceKind(req.taskId);
      const saved = loadLatestStoredState(this.store, req.taskId);
      const state = saved ?? this.stateFromEnvelope(env, sourceKind, this.initialController(env, sourceKind));

      if (isTerminalA2ATaskStatus(state.status)) {
        throw new A2AProtocolError("task_settled", `任务已处于终态 ${state.status}，无法转交`);
      }

      const trustedFrom = this.assertHandoffController(req.from, state);

      if (req.expectedVersion !== state.version) {
        throw new A2AProtocolError(
          "version_conflict",
          `任务版本冲突：期望 v${req.expectedVersion}，当前为 v${state.version}`,
          { expectedVersion: req.expectedVersion, actualVersion: state.version },
        );
      }

      const resolvedTarget = this.resolveTargetAgentFromStore(req.to, env.runId);
      const targetPermissions = this.resolveTargetPermissions(
        resolvedTarget.agent,
        resolvedTarget.storeMode,
        resolvedTarget.storeAllowedTools,
        req.requiredPermissions,
      );

      checkA2APermissionCompatibility({
        currentPermissions: state.permissions,
        requiredCapabilities: req.requiredCapabilities,
        requiredPermissions: req.requiredPermissions,
        targetAgent: resolvedTarget.agent,
        targetRole: req.targetRole,
        targetPermissions,
      });

      const baseAncestry = state.ancestry ?? env.contextSummaryRef?.ancestry ?? [];
      const nextAncestry = detectA2ADelegationCycle({
        ancestry: baseAncestry,
        from: trustedFrom,
        to: resolvedTarget.agent,
        maxDepth: state.permissions.maxDepth ?? A2A_LIMITS.maxDepth,
      });

      const ts = this.clock();
      const nextVersion = state.version + 1;
      const newAssignmentId = id();
      const superseded = new Set(state.supersededAssignments ?? []);
      if (state.assignmentId) superseded.add(state.assignmentId);

      const nextPermissions = pickNarrowerPermissions(
        state.permissions,
        req.requiredPermissions,
        resolvedTarget.agent.capabilities ?? [],
        resolvedTarget.storeAllowedTools,
        targetPermissions?.mode,
      );
      const normalizedTarget: A2AAgentRef = {
        ...resolvedTarget.agent,
        role: req.targetRole,
        capabilities: nextPermissions.capabilities,
      };
      const targetIsWorker = normalizedTarget.kind === "worker" && !this.isControllerRole(req.targetRole);
      const nextController: A2AAgentRef = targetIsWorker ? trustedFrom : normalizedTarget;
      const nextStatus: A2ATaskStatus = normalizedTarget.kind === "worker" ? "in_progress" : "delegated";

      const prevCtx = restoreContextFromAudit(this.store, state.contextSummaryRef) ?? env.contextSummaryRef;
      const nextCtx: A2AContextSummaryRef = {
        kind: req.contextSummaryRef?.kind ?? prevCtx?.kind ?? "handover",
        ...(req.contextSummaryRef?.refId ?? prevCtx?.refId ? { refId: req.contextSummaryRef?.refId ?? prevCtx?.refId } : {}),
        ...(req.contextSummaryRef?.summary ?? prevCtx?.summary ? { summary: req.contextSummaryRef?.summary ?? prevCtx?.summary } : {}),
        ...(req.contextSummaryRef?.digest ?? prevCtx?.digest ? { digest: req.contextSummaryRef?.digest ?? prevCtx?.digest } : {}),
        ancestry: nextAncestry,
      };

      const nextGoalEnc = req.goal ? this.store.encrypt(req.goal) : state.goalEnc;
      const nextCriteria = req.completionCriteria ?? state.completionCriteria ?? [];
      const nextState: A2AStoredState = {
        ...state,
        assignmentId: newAssignmentId,
        sender: trustedFrom,
        receiver: normalizedTarget,
        controller: nextController,
        role: req.targetRole,
        ...(nextGoalEnc ? { goalEnc: nextGoalEnc } : {}),
        completionCriteria: nextCriteria,
        permissions: nextPermissions,
        contextSummaryRef: stripContextForAudit(this.store, nextCtx),
        status: nextStatus,
        version: nextVersion,
        supersededAssignments: [...superseded],
        ancestry: nextAncestry,
        ...(sourceKind === "bot_delegation" && !state.handedOffFromCallId && state.assignmentId
          ? { handedOffFromCallId: state.assignmentId }
          : {}),
        handoffCount: state.handoffCount + 1,
        updatedAt: ts,
      };

      this.applyHandoffPersistence({
        sourceKind,
        taskId: req.taskId,
        nextState,
        target: normalizedTarget,
        goal: req.goal,
        ts,
      });

      this.saveState(nextState);

      const event = parseA2ATaskEvent(
        {
          protocolVersion: A2A_PROTOCOL_VERSION,
          eventId: id(),
          kind: "handed_off",
          taskId: req.taskId,
          parentTaskId: state.parentTaskId,
          rootTaskId: state.rootTaskId,
          assignmentId: newAssignmentId,
          ...(state.dispatchId ? { dispatchId: state.dispatchId } : {}),
          ...(state.runId ? { runId: state.runId } : {}),
          sender: trustedFrom,
          receiver: normalizedTarget,
          role: req.targetRole,
          fromStatus: state.status,
          toStatus: nextStatus,
          version: nextVersion,
          expectedVersion: req.expectedVersion,
          idempotencyKey: `${req.idempotencyKey}:event`,
          contextSummaryRef: nextCtx,
          ...(req.reason ? { reason: req.reason } : {}),
          occurredAt: ts,
        },
        { allowSelfParticipant: true },
      );
      this.appendEvent(event);

      const envelope = this.resolveEnvelope(req.taskId);
      const response: Omit<A2AHandoffResult, "idempotent"> = {
        ok: true,
        taskId: req.taskId,
        rootTaskId: state.rootTaskId,
        parentTaskId: state.parentTaskId,
        assignmentId: newAssignmentId,
        version: nextVersion,
        envelope,
        event,
      };
      this.writeReceipt(A2A_HANDOFF_COMMAND, receiptKey, reqHash, response);
      return { ...response, idempotent: false };
    });
  }

  private detectSourceKind(taskId: string): A2ATaskSourceKind {
    if (taskId.startsWith("dispatch:")) return "bot_dispatch";
    if (taskId.startsWith("ext:")) return "ext_delegation";
    if (this.store.get("SELECT 1 FROM cli_team_tasks WHERE id=?", taskId)) return "team_task";
    if (this.store.get("SELECT 1 FROM a2a_messages WHERE child_task_id=?", taskId)) return "bot_delegation";
    return "bot_task";
  }

  private envelopeFromStoredState(saved: A2AStoredState): A2ATaskEnvelope {
    const goal = decryptSafe(this.store, saved.goalEnc) ?? `任务 ${saved.taskId}`;
    const ctx = restoreContextFromAudit(this.store, saved.contextSummaryRef);
    return parseA2ATaskEnvelope(
      {
        protocolVersion: saved.protocolVersion,
        taskId: saved.taskId,
        parentTaskId: saved.parentTaskId,
        rootTaskId: saved.rootTaskId,
        ...(saved.assignmentId ? { assignmentId: saved.assignmentId } : {}),
        ...(saved.dispatchId ? { dispatchId: saved.dispatchId } : {}),
        ...(saved.runId ? { runId: saved.runId } : {}),
        sender: saved.sender,
        receiver: saved.receiver,
        role: saved.role,
        goal,
        completionCriteria: saved.completionCriteria ?? [],
        permissions: saved.permissions,
        workspaceRef: saved.workspaceRef,
        contextSummaryRef: ctx,
        status: saved.status,
        version: saved.version,
        idempotencyKey: saved.idempotencyKey,
        createdAt: saved.createdAt,
        updatedAt: saved.updatedAt,
      },
      { allowSelfParticipant: true },
    );
  }

  private mapRootBotTaskToEnvelope(task: Row): A2ATaskEnvelope {
    const taskId = String(task.id);
    const saved = loadLatestStoredState(this.store, taskId);
    const botId = String(task.bot_id);
    const owner = saved?.sender ?? { kind: "system" as const, id: "user", role: BOT_TEAM_LEAD_ROLE };
    const receiverInfo = buildBotAgentRef(this.store, botId, saved?.role ?? BOT_TEAM_LEAD_ROLE);
    const receiver = saved?.receiver ?? receiverInfo.agent;
    const restoredCtx = restoreContextFromAudit(this.store, saved?.contextSummaryRef);
    const legacyStatus = mapBotTaskStatus(task.status);
    const status = resolvePersistedStatus(saved, legacyStatus, Number(task.ended_at ?? task.created_at ?? 0));
    return parseA2ATaskEnvelope(
      {
        protocolVersion: A2A_PROTOCOL_VERSION,
        taskId,
        parentTaskId: null,
        rootTaskId: taskId,
        ...(saved?.assignmentId ? { assignmentId: saved.assignmentId } : {}),
        sender: owner,
        receiver,
        role: saved?.role ?? receiver.role,
        goal: decryptSafe(this.store, saved?.goalEnc) ?? (String(task.objective ?? "").trim() || `任务 ${taskId}`),
        completionCriteria: saved?.completionCriteria ?? [],
        permissions: saved?.permissions ?? {
          mode: receiverInfo.mode,
          capabilities: receiver.capabilities,
          ...(receiverInfo.allowedTools ? { allowedTools: receiverInfo.allowedTools } : {}),
          allowHandoff: true,
          maxDepth: A2A_LIMITS.maxDepth,
        },
        workspaceRef: saved?.workspaceRef ?? {
          workspaceId: this.store.workspace,
          conversationId: String(task.conversation_id),
        },
        contextSummaryRef: restoredCtx ?? { kind: "none", ...(saved?.ancestry?.length ? { ancestry: saved.ancestry } : {}) },
        status,
        version: Math.max(1, Number(task.version ?? 1), Number(saved?.version ?? 1)),
        idempotencyKey: saved?.idempotencyKey ?? `task:${taskId}`,
        createdAt: Number(task.created_at ?? 0),
        updatedAt: Number(saved?.updatedAt ?? task.ended_at ?? task.created_at ?? 0),
      },
      { allowSelfParticipant: true },
    );
  }

  private stateFromEnvelope(env: A2ATaskEnvelope, sourceKind: A2ATaskSourceKind, controller: A2AAgentRef): A2AStoredState {
    return {
      protocolVersion: A2A_PROTOCOL_VERSION,
      taskId: env.taskId,
      parentTaskId: env.parentTaskId,
      rootTaskId: env.rootTaskId,
      sourceKind,
      ...(env.assignmentId ? { assignmentId: env.assignmentId } : {}),
      ...(env.dispatchId ? { dispatchId: env.dispatchId } : {}),
      ...(env.runId ? { runId: env.runId } : {}),
      sender: env.sender,
      receiver: env.receiver,
      controller,
      role: env.role,
      completionCriteria: env.completionCriteria,
      permissions: env.permissions,
      workspaceRef: env.workspaceRef,
      contextSummaryRef: stripContextForAudit(this.store, env.contextSummaryRef),
      status: env.status,
      version: env.version,
      idempotencyKey: env.idempotencyKey,
      ancestry: env.contextSummaryRef?.ancestry ?? [],
      handoffCount: 0,
      createdAt: env.createdAt,
      updatedAt: env.updatedAt,
    };
  }

  private initialController(env: A2ATaskEnvelope, sourceKind: A2ATaskSourceKind): A2AAgentRef {
    if (sourceKind === "team_task") return env.sender;
    return env.receiver;
  }

  private isControllerRole(role: string): boolean {
    const caps = deriveRoleCapabilities(role, "default");
    return caps.includes("handoff") || caps.includes("orchestrate");
  }

  private assertHandoffController(from: A2AAgentRef, state: A2AStoredState): A2AAgentRef {
    let matchedHolder: A2AAgentRef | undefined;
    if (sameAgentRef(from, state.controller)) {
      matchedHolder = state.controller;
    } else if (
      state.handoffCount === 0
      && (state.sourceKind === "bot_dispatch" || state.sourceKind === "bot_delegation")
      && sameAgentRef(from, state.sender)
    ) {
      matchedHolder = state.sender;
    }

    if (!matchedHolder) {
      throw new A2AProtocolError(
        "not_owner",
        `发送方 ${agentIdentityKey(from)} 不是当前任务持有者 ${agentIdentityKey(state.controller)}，无权 handoff`,
      );
    }

    if (
      matchedHolder.kind === "session"
      && matchedHolder.sessionKey
      && from.sessionKey
      && from.sessionKey !== matchedHolder.sessionKey
    ) {
      throw new A2AProtocolError("not_owner", "发送方 sessionKey 与当前持有者不匹配");
    }

    // Never trust caller-supplied `from.capabilities`; verify authority from the stored controller record.
    const storedCaps = matchedHolder.capabilities ?? deriveRoleCapabilities(matchedHolder.role, "default");
    if (
      matchedHolder.kind === "worker"
      && !this.isControllerRole(matchedHolder.role)
      && !storedCaps.includes("handoff")
    ) {
      throw new A2AProtocolError("permission_mismatch", `角色 ${matchedHolder.role} 不具备任务 handoff 权限`);
    }
    return matchedHolder;
  }

  private assertClaimedCapabilitiesAllowed(
    claimed: readonly string[] | undefined,
    actual: readonly string[],
    targetLabel: string,
  ): void {
    if (!claimed?.length) return;
    const actualSet = new Set(actual);
    for (const cap of claimed) {
      if (!actualSet.has(cap)) {
        throw new A2AProtocolError(
          "permission_mismatch",
          `目标 ${targetLabel} 未持有声明的能力：${cap}`,
          { claimedCapability: cap },
        );
      }
    }
  }

  private resolveTargetAgentFromStore(
    to: A2AAgentRef,
    runId?: string,
  ): { agent: A2AAgentRef; storeMode?: A2APermissionMode; storeAllowedTools?: string[] } {
    if (to.kind === "system") {
      throw new A2AProtocolError("permission_mismatch", "不能将任务 handoff 给 system");
    }

    if (to.kind === "bot" || to.kind === "external_bot") {
      const bot = this.store.get("SELECT id, name FROM bots WHERE id=? AND status=?", to.id, "active");
      const isExt = this.store.isExternalBot(to.id);
      if (!bot && !isExt) {
        if (this.store.get("SELECT 1 FROM bots WHERE id=?", to.id)) {
          throw new A2AProtocolError("permission_mismatch", `目标 Bot ${to.id} 已归档或停用`);
        }
        throw new A2AProtocolError("not_found", `未找到目标 Bot：${to.id}`);
      }
      if (to.kind === "bot" && isExt) {
        throw new A2AProtocolError("permission_mismatch", `目标 ${to.id} 为外部 Bot，identity kind 不匹配`);
      }
      const refInfo = buildBotAgentRef(this.store, to.id, to.role);
      const actualCaps = refInfo.agent.capabilities ?? [];
      this.assertClaimedCapabilitiesAllowed(to.capabilities, actualCaps, to.id);
      return {
        storeMode: refInfo.mode,
        ...(refInfo.allowedTools !== undefined ? { storeAllowedTools: [...refInfo.allowedTools] } : {}),
        agent: {
          ...refInfo.agent,
          ...(to.label ? { label: to.label } : {}),
        },
      };
    }

    if (to.kind === "worker") {
      const worker = runId
        ? this.store.get(
            "SELECT * FROM cli_team_workers WHERE run_id=? AND (id=? OR name=?)",
            runId,
            to.id,
            to.id,
          )
        : undefined;
      if (worker) {
        if (String(worker.status) === "failed") {
          throw new A2AProtocolError("not_found", `目标工人 ${String(worker.name)} 已失败，不能接手任务`);
        }
        const workerEngine = isCliEngine(worker.engine) ? worker.engine : undefined;
        if (to.engine && workerEngine && to.engine !== workerEngine) {
          throw new A2AProtocolError("permission_mismatch", `目标工人引擎 ${workerEngine} 与请求不符`);
        }
        const live = worker.session_key ? this.liveSessionResolver?.(String(worker.session_key)) : undefined;
        const storeMode = toA2APermissionMode(live?.permissions ?? worker.permissions);
        const workerRole = worker.role ? String(worker.role).trim() : DEFAULT_WORKER_ROLE;
        const actualCaps = Array.isArray(live?.capabilities)
          ? [...new Set(live.capabilities.map((c) => String(c).trim().toLowerCase()).filter(Boolean))]
          : deriveRoleCapabilities(workerRole, storeMode);
        this.assertClaimedCapabilitiesAllowed(to.capabilities, actualCaps, String(worker.name));
        const storeAllowedTools = Array.isArray(live?.allowedTools)
          ? [...new Set(live.allowedTools.map((t) => String(t).trim()).filter(Boolean))]
          : undefined;
        return {
          storeMode,
          ...(storeAllowedTools !== undefined ? { storeAllowedTools } : {}),
          agent: {
            kind: "worker",
            id: String(worker.id),
            role: workerRole,
            label: to.label ?? String(worker.name),
            ...(workerEngine ? { engine: workerEngine } : {}),
            ...(worker.device_id ? { deviceId: String(worker.device_id) } : {}),
            ...(worker.session_key ? { sessionKey: String(worker.session_key) } : {}),
            capabilities: actualCaps,
          },
        };
      }
      if (to.sessionKey) {
        const sessionTarget = this.lookupVerifiedSession(to.sessionKey, to, "worker");
        if (sessionTarget) return sessionTarget;
      }
      throw new A2AProtocolError("not_found", `未找到目标执行 Agent：${to.id}`);
    }

    // to.kind === "session"
    const targetKey = to.sessionKey ?? to.id;
    const verifiedSession = this.lookupVerifiedSession(targetKey, to, "session");
    if (!verifiedSession) {
      throw new A2AProtocolError("not_found", `未找到目标会话 Agent：${targetKey}`);
    }
    return verifiedSession;
  }

  private resolveTrustedSessionIdentity(
    sessionKey: string,
    live: A2ALiveSessionInfo | null | undefined,
  ): {
    trustedRole: string | undefined;
    storeMode: A2APermissionMode;
    actualCaps: string[];
    storeAllowedTools?: string[];
  } {
    const activeLeadRun = this.store.get(
      "SELECT id FROM cli_team_runs WHERE lead_key=? AND status IN (?,?) ORDER BY updated_at DESC, rowid DESC LIMIT 1",
      sessionKey,
      "active",
      "paused",
    );
    const workerRow = this.store.get(
      `SELECT role, permissions, status FROM cli_team_workers
       WHERE session_key=?
       ORDER BY CASE status WHEN ? THEN 0 ELSE 1 END, updated_at DESC, rowid DESC LIMIT 1`,
      sessionKey,
      "active",
    );
    const dispatchLeadRow = this.store.get(
      `SELECT status FROM bot_cli_dispatches
       WHERE session_key=?
       ORDER BY CASE status WHEN ? THEN 0 WHEN ? THEN 1 WHEN ? THEN 2 ELSE 3 END, updated_at DESC, rowid DESC LIMIT 1`,
      sessionKey,
      "running",
      "reviewing",
      "needs_user",
    );
    const anyLeadRun = activeLeadRun
      ?? this.store.get(
        "SELECT id FROM cli_team_runs WHERE lead_key=? ORDER BY updated_at DESC, rowid DESC LIMIT 1",
        sessionKey,
      );
    const workbenchRow = this.store.get(
      "SELECT kind FROM cli_agent_workbench WHERE session_key=? AND deleted_at IS NULL ORDER BY updated_at DESC, rowid DESC LIMIT 1",
      sessionKey,
    );

    const storeMode: A2APermissionMode = live?.permissions !== undefined
      ? toA2APermissionMode(live.permissions)
      : workerRow?.permissions !== undefined
        ? toA2APermissionMode(workerRow.permissions)
        : "default";

    let trustedRole: string | undefined;
    if (typeof live?.role === "string" && live.role.trim()) {
      trustedRole = live.role.trim();
    } else if (activeLeadRun) {
      trustedRole = BOT_TEAM_LEAD_ROLE;
    } else if (workerRow && String(workerRow.status) === "active") {
      trustedRole = workerRow.role ? String(workerRow.role).trim() : DEFAULT_WORKER_ROLE;
    } else if (dispatchLeadRow || anyLeadRun) {
      trustedRole = BOT_TEAM_LEAD_ROLE;
    } else if (workerRow) {
      trustedRole = workerRow.role ? String(workerRow.role).trim() : DEFAULT_WORKER_ROLE;
    } else if (workbenchRow?.kind === "worker") {
      trustedRole = DEFAULT_WORKER_ROLE;
    }

    const storeAllowedTools = Array.isArray(live?.allowedTools)
      ? [...new Set(live.allowedTools.map((t) => String(t).trim()).filter(Boolean))]
      : undefined;

    const actualCaps = Array.isArray(live?.capabilities)
      ? [...new Set(live.capabilities.map((c) => String(c).trim().toLowerCase()).filter(Boolean))]
      : deriveRoleCapabilities(trustedRole ?? DEFAULT_TASK_ROLE, storeMode);

    return {
      trustedRole,
      storeMode,
      actualCaps,
      ...(storeAllowedTools !== undefined ? { storeAllowedTools } : {}),
    };
  }

  private lookupVerifiedSession(
    sessionKey: string,
    to: A2AAgentRef,
    kind: "session" | "worker",
  ): { agent: A2AAgentRef; storeMode?: A2APermissionMode; storeAllowedTools?: string[] } | undefined {
    const live = this.liveSessionResolver?.(sessionKey);
    const dbSession = this.store.get("SELECT key, engine, device_id, state FROM cli_agent_sessions WHERE key=?", sessionKey);
    if (!live && !dbSession) return undefined;
    if (live?.archived) {
      throw new A2AProtocolError("not_found", `目标会话 ${sessionKey} 已归档`);
    }

    const parsed = parseCliKey(sessionKey);
    const actualEngine = live?.engine ?? (dbSession?.engine && isCliEngine(dbSession.engine) ? dbSession.engine : parsed?.engine);
    const actualDeviceId = live?.deviceId ?? (dbSession?.device_id ? String(dbSession.device_id) : parsed?.deviceId);
    if (to.engine && actualEngine && to.engine !== actualEngine) {
      throw new A2AProtocolError("permission_mismatch", `目标会话引擎 ${actualEngine} 与请求引擎 ${to.engine} 不匹配`);
    }
    if (to.deviceId && actualDeviceId && to.deviceId !== actualDeviceId) {
      throw new A2AProtocolError("permission_mismatch", `目标设备 ${actualDeviceId} 与请求设备 ${to.deviceId} 不匹配`);
    }

    const identity = this.resolveTrustedSessionIdentity(sessionKey, live);
    const actualRole = identity.trustedRole ?? DEFAULT_TASK_ROLE;
    const requestedRole = to.role.trim();

    if (!identity.trustedRole && requestedRole !== actualRole) {
      throw new A2AProtocolError(
        "permission_mismatch",
        `目标会话 ${sessionKey} 缺少可信角色记录，拒绝声明为 ${requestedRole}`,
      );
    }
    if (requestedRole !== actualRole) {
      const requestedRoleCaps = deriveRoleCapabilities(requestedRole, identity.storeMode)
        .filter((cap) => !cap.startsWith("workspace:"));
      const actualCapSet = new Set(identity.actualCaps);
      if (
        (this.isControllerRole(requestedRole) && !this.isControllerRole(actualRole))
        || requestedRoleCaps.some((cap) => !actualCapSet.has(cap))
      ) {
        throw new A2AProtocolError(
          "permission_mismatch",
          `目标会话 ${sessionKey} 的可信角色为 ${actualRole}，拒绝越权声明为 ${requestedRole}`,
        );
      }
    }

    this.assertClaimedCapabilitiesAllowed(to.capabilities, identity.actualCaps, sessionKey);

    return {
      storeMode: identity.storeMode,
      ...(identity.storeAllowedTools !== undefined ? { storeAllowedTools: identity.storeAllowedTools } : {}),
      agent: {
        kind,
        id: to.id,
        role: actualRole,
        ...(to.label ? { label: to.label } : {}),
        ...(actualEngine ? { engine: actualEngine } : {}),
        ...(actualDeviceId ? { deviceId: actualDeviceId } : {}),
        sessionKey,
        capabilities: identity.actualCaps,
      },
    };
  }

  private resolveTargetPermissions(
    agent: A2AAgentRef,
    storeMode: A2APermissionMode | undefined,
    storeAllowedTools: readonly string[] | undefined,
    required: Partial<A2APermissionScope> | undefined,
  ): A2APermissionScope | undefined {
    if (!storeMode && storeAllowedTools === undefined && !required?.mode && !agent.capabilities?.length) {
      return undefined;
    }
    const mode = storeMode ?? required?.mode ?? "default";
    return {
      mode,
      capabilities: agent.capabilities,
      ...(storeAllowedTools !== undefined ? { allowedTools: [...storeAllowedTools] } : {}),
    };
  }

  private applyHandoffPersistence(params: {
    sourceKind: A2ATaskSourceKind;
    taskId: string;
    nextState: A2AStoredState;
    target: A2AAgentRef;
    goal?: string;
    ts: number;
  }): void {
    const { sourceKind, taskId, nextState, target, goal, ts } = params;

    if (sourceKind === "team_task") {
      const task = this.store.get("SELECT * FROM cli_team_tasks WHERE id=?", taskId);
      if (!task) return;

      this.store.run(
        "UPDATE cli_team_dispatches SET status=?, settled_at=?, updated_at=? WHERE task_id=? AND status IN (?, ?)",
        "stopped",
        ts,
        ts,
        taskId,
        "starting",
        "running",
      );

      let nextWorkerId = task.worker_id ? String(task.worker_id) : null;
      if (target.kind === "worker") {
        const matchedWorker = this.store.get(
          "SELECT id FROM cli_team_workers WHERE run_id=? AND (id=? OR name=?)",
          String(task.run_id),
          target.id,
          target.id,
        );
        if (matchedWorker) {
          nextWorkerId = String(matchedWorker.id);
          this.store.insert("cli_team_dispatches", {
            id: nextState.assignmentId!,
            task_id: taskId,
            worker_id: nextWorkerId,
            start_op_id: null,
            retry_of: null,
            followup_spec: null,
            failures: 0,
            status: "running",
            nudged_turn: null,
            last_action_turn: null,
            created_at: ts,
            updated_at: ts,
            settled_at: null,
          });
        }
      }

      const existingLaunch = parseJsonObject<Record<string, unknown>>(task.launch_json) ?? {};
      const nextLaunchA2a: A2ATaskLaunchMeta = {
        protocolVersion: A2A_PROTOCOL_VERSION,
        parentTaskId: nextState.parentTaskId,
        rootTaskId: nextState.rootTaskId,
        assignmentId: nextState.assignmentId,
        ...(nextState.dispatchId ? { dispatchId: nextState.dispatchId } : {}),
        version: nextState.version,
        idempotencyKey: nextState.idempotencyKey,
        role: nextState.role,
        sender: nextState.sender,
        receiver: nextState.receiver,
        controller: nextState.controller,
        supersededAssignments: nextState.supersededAssignments,
        ancestry: nextState.ancestry,
        permissions: nextState.permissions,
        completionCriteria: nextState.completionCriteria,
        contextSummaryRef: nextState.contextSummaryRef
          ? {
              kind: nextState.contextSummaryRef.kind,
              ...(nextState.contextSummaryRef.refId ? { refId: nextState.contextSummaryRef.refId } : {}),
              ...(nextState.contextSummaryRef.digest ? { digest: nextState.contextSummaryRef.digest } : {}),
              ...(nextState.contextSummaryRef.ancestry ? { ancestry: nextState.contextSummaryRef.ancestry } : {}),
            }
          : null,
        handoffCount: nextState.handoffCount,
      };
      const nextLaunch = {
        ...existingLaunch,
        ...(goal ? { goal } : {}),
        a2a: nextLaunchA2a,
      };
      const encryptedSpec = goal ? this.store.encrypt(goal) : String(task.spec);
      this.store.run(
        "UPDATE cli_team_tasks SET worker_id=?, role=?, spec=?, launch_json=?, rounds=rounds+1, status=?, updated_at=? WHERE id=?",
        nextWorkerId,
        nextState.role,
        encryptedSpec,
        JSON.stringify(nextLaunch),
        "running",
        ts,
        taskId,
      );
      this.store.run("UPDATE cli_team_runs SET updated_at=? WHERE id=?", ts, String(task.run_id));
      return;
    }

    if (sourceKind === "bot_dispatch") {
      const cleanId = taskId.replace(/^dispatch:/, "");
      if (target.kind === "session" && target.sessionKey) {
        const collision = this.store.get(
          "SELECT id FROM bot_cli_dispatches WHERE session_key=? AND status IN (?, ?) AND id!=?",
          target.sessionKey,
          "running",
          "reviewing",
          cleanId,
        );
        if (collision) {
          throw new A2AProtocolError("version_conflict", `目标会话 ${target.sessionKey} 已有进行中的派活`);
        }
        this.store.run(
          "UPDATE bot_cli_dispatches SET session_key=?, updated_at=? WHERE id=?",
          target.sessionKey,
          ts,
          cleanId,
        );
      } else {
        this.store.run("UPDATE bot_cli_dispatches SET updated_at=? WHERE id=?", ts, cleanId);
      }
      return;
    }

    if (sourceKind === "bot_delegation" || sourceKind === "bot_task") {
      this.store.run("UPDATE tasks SET version=version+1 WHERE id=?", taskId);
      if (sourceKind === "bot_delegation" && nextState.handedOffFromCallId) {
        this.store.run(
          "UPDATE a2a_messages SET status=?, finished_at=? WHERE call_id=? AND status IN (?, ?) AND receiver_bot_id!=?",
          "cancelled",
          ts,
          nextState.handedOffFromCallId,
          "queued",
          "running",
          target.id,
        );
      }
    }
  }

  private saveState(state: A2AStoredState): void {
    this.store.audit(A2A_AUDIT_STATE_ACTION, A2A_AUDIT_ENTITY, state.taskId, state);
  }

  private appendEvent(event: A2ATaskEvent): void {
    const { summary, contextSummaryRef, ...rest } = event;
    const record: A2AStoredEventRecord = {
      event: rest,
      ...(contextSummaryRef !== undefined ? { contextSummaryRef: stripContextForAudit(this.store, contextSummaryRef) } : {}),
      ...(summary ? { summaryEnc: this.store.encrypt(summary) } : {}),
    };
    this.store.audit(A2A_AUDIT_EVENT_ACTION, A2A_AUDIT_ENTITY, event.taskId, record);
  }

  private readReceipt(
    commandType: string,
    idempotencyKey: string,
  ): { requestHash: string; result: Record<string, unknown> } | undefined {
    const row = this.store.get(
      "SELECT request_hash, result_json FROM command_receipts WHERE workspace_id=? AND actor_user_id=? AND command_type=? AND idempotency_key=?",
      this.store.workspace,
      this.store.owner,
      commandType,
      idempotencyKey,
    );
    if (!row) return undefined;
    const result = parseJsonObject<Record<string, unknown>>(row.result_json) ?? {};
    return { requestHash: String(row.request_hash), result };
  }

  private tryClaimReceipt(
    commandType: string,
    idempotencyKey: string,
    requestHash: string,
    result: unknown,
  ): boolean {
    const res = this.store.run(
      `INSERT OR IGNORE INTO command_receipts(workspace_id, actor_user_id, command_type, idempotency_key, request_hash, result_json, created_at)
       VALUES(?,?,?,?,?,?,?)`,
      this.store.workspace,
      this.store.owner,
      commandType,
      idempotencyKey,
      requestHash,
      JSON.stringify(result),
      this.clock(),
    );
    return Number(res.changes ?? 0) === 1;
  }

  private writeReceipt(
    commandType: string,
    idempotencyKey: string,
    requestHash: string,
    result: unknown,
  ): void {
    this.tryClaimReceipt(commandType, idempotencyKey, requestHash, result);
  }
}

