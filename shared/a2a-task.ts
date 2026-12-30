// Versioned unified A2A task envelope, lifecycle event, and handoff contract.
// Pure TypeScript with zero Node or DOM imports so Core, workers, and clients
// share identical boundary validation and state transition rules.
import { isCliEngine, type CliEngine, type CliSessionKey } from "./cli-agents.ts";

export const A2A_PROTOCOL_VERSION = 1 as const;

export const A2A_AGENT_KINDS = ["bot", "session", "worker", "external_bot", "system"] as const;
export type A2AAgentKind = (typeof A2A_AGENT_KINDS)[number];

export const A2A_TASK_STATUSES = [
  "created",
  "delegated",
  "in_progress",
  "blocked",
  "delivered",
  "review_requested",
  "accepted",
  "failed",
  "cancelled",
] as const;
export type A2ATaskStatus = (typeof A2A_TASK_STATUSES)[number];

export const A2A_TASK_EVENT_KINDS = [
  "created",
  "accepted",
  "delegated",
  "progress",
  "blocked",
  "delivered",
  "review_requested",
  "handed_off",
  "failed",
  "cancelled",
] as const;
export type A2ATaskEventKind = (typeof A2A_TASK_EVENT_KINDS)[number];

export const A2A_ACCEPT_SCOPES = ["intake", "completion"] as const;
export type A2AAcceptScope = (typeof A2A_ACCEPT_SCOPES)[number];

export const A2A_PERMISSION_MODES = ["readonly", "default", "full", "scoped"] as const;
export type A2APermissionMode = (typeof A2A_PERMISSION_MODES)[number];

export const A2A_CONTEXT_KINDS = ["inline", "memory", "handover", "transcript", "mail", "none"] as const;
export type A2AContextKind = (typeof A2A_CONTEXT_KINDS)[number];

export const A2A_LIMITS = {
  id: 128,
  actorId: 160,
  idempotencyKey: 160,
  role: 64,
  label: 120,
  capability: 64,
  capabilitiesMax: 32,
  allowedToolsMax: 128,
  goal: 16_000,
  criterion: 500,
  criteriaMax: 16,
  summary: 4_000,
  reason: 1_000,
  path: 4_096,
  refId: 256,
  digest: 128,
  sessionKey: 256,
  ancestryMax: 16,
  maxDepth: 8,
} as const;

export type A2AErrorCode =
  | "invalid_envelope"
  | "unsupported_version"
  | "unknown_field"
  | "invalid_path"
  | "duplicate_request"
  | "idempotency_conflict"
  | "stale_assignment"
  | "permission_mismatch"
  | "cycle_detected"
  | "depth_exceeded"
  | "version_conflict"
  | "task_settled"
  | "not_owner"
  | "not_found"
  | "invalid_transition";

export class A2AProtocolError extends Error {
  constructor(
    readonly code: A2AErrorCode,
    message: string,
    readonly details?: Record<string, unknown>,
  ) {
    super(message);
    this.name = "A2AProtocolError";
  }
}

export interface A2AAgentRef {
  kind: A2AAgentKind;
  id: string;
  role: string;
  label?: string;
  engine?: CliEngine;
  capabilities?: string[];
  deviceId?: string;
  sessionKey?: CliSessionKey | string;
}

export interface A2APermissionScope {
  mode: A2APermissionMode;
  capabilities?: string[];
  allowedTools?: string[];
  allowHandoff?: boolean;
  maxDepth?: number;
}

export interface A2AWorkspaceRef {
  workspaceId: string;
  cwd?: string;
  deviceId?: string;
  repoRoot?: string;
  branch?: string;
  baseRef?: string;
  conversationId?: string;
}

export interface A2AContextSummaryRef {
  kind: A2AContextKind;
  refId?: string;
  summary?: string;
  digest?: string;
  ancestry?: string[];
}

export interface A2ATaskEnvelope {
  protocolVersion: number;
  taskId: string;
  parentTaskId: string | null;
  rootTaskId: string;
  assignmentId?: string;
  dispatchId?: string;
  runId?: string;
  sender: A2AAgentRef;
  receiver: A2AAgentRef;
  role: string;
  goal: string;
  completionCriteria: string[];
  permissions: A2APermissionScope;
  workspaceRef: A2AWorkspaceRef;
  contextSummaryRef: A2AContextSummaryRef | null;
  status: A2ATaskStatus;
  version: number;
  idempotencyKey: string;
  createdAt: number;
  updatedAt: number;
}

export interface A2ATaskEvent {
  protocolVersion: number;
  eventId: string;
  kind: A2ATaskEventKind;
  scope?: A2AAcceptScope;
  taskId: string;
  parentTaskId: string | null;
  rootTaskId: string;
  assignmentId?: string;
  dispatchId?: string;
  runId?: string;
  sender: A2AAgentRef;
  receiver: A2AAgentRef;
  role: string;
  fromStatus?: A2ATaskStatus;
  toStatus: A2ATaskStatus;
  version: number;
  expectedVersion?: number;
  idempotencyKey: string;
  contextSummaryRef?: A2AContextSummaryRef | null;
  summary?: string;
  reason?: string;
  occurredAt: number;
}

export interface A2ATaskHandoffRequest {
  protocolVersion?: number;
  taskId: string;
  expectedVersion: number;
  idempotencyKey: string;
  from: A2AAgentRef;
  to: A2AAgentRef;
  targetRole: string;
  requiredCapabilities: string[];
  requiredPermissions?: Partial<A2APermissionScope>;
  goal?: string;
  completionCriteria?: string[];
  contextSummaryRef?: A2AContextSummaryRef | null;
  reason?: string;
}

const CAPABILITY_RE = /^[a-z0-9][a-z0-9:_.-]{0,63}$/;
function hasControlChars(value: string, allowNewlines: boolean): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (allowNewlines && (code === 0x09 || code === 0x0a || code === 0x0d)) continue;
    if (code <= 0x1f || code === 0x7f) return true;
    if (!allowNewlines && (code === 0x85 || code === 0x2028 || code === 0x2029)) return true;
  }
  return false;
}
const WINDOWS_PATH_RE = /^(?:[A-Za-z]:[\\/]|\\\\)/;

const ENVELOPE_KEYS = new Set([
  "protocolVersion",
  "taskId",
  "parentTaskId",
  "rootTaskId",
  "assignmentId",
  "dispatchId",
  "runId",
  "sender",
  "receiver",
  "role",
  "goal",
  "completionCriteria",
  "permissions",
  "workspaceRef",
  "contextSummaryRef",
  "status",
  "version",
  "idempotencyKey",
  "createdAt",
  "updatedAt",
]);

const EVENT_KEYS = new Set([
  "protocolVersion",
  "eventId",
  "kind",
  "scope",
  "taskId",
  "parentTaskId",
  "rootTaskId",
  "assignmentId",
  "dispatchId",
  "runId",
  "sender",
  "receiver",
  "role",
  "fromStatus",
  "toStatus",
  "version",
  "expectedVersion",
  "idempotencyKey",
  "contextSummaryRef",
  "summary",
  "reason",
  "occurredAt",
]);

const AGENT_REF_KEYS = new Set([
  "kind",
  "id",
  "role",
  "label",
  "engine",
  "capabilities",
  "deviceId",
  "sessionKey",
]);

const PERMISSION_KEYS = new Set([
  "mode",
  "capabilities",
  "allowedTools",
  "allowHandoff",
  "maxDepth",
]);

const WORKSPACE_REF_KEYS = new Set([
  "workspaceId",
  "cwd",
  "deviceId",
  "repoRoot",
  "branch",
  "baseRef",
  "conversationId",
]);

const CONTEXT_REF_KEYS = new Set([
  "kind",
  "refId",
  "summary",
  "digest",
  "ancestry",
]);

const HANDOFF_REQUEST_KEYS = new Set([
  "protocolVersion",
  "taskId",
  "expectedVersion",
  "idempotencyKey",
  "from",
  "to",
  "targetRole",
  "requiredCapabilities",
  "requiredPermissions",
  "goal",
  "completionCriteria",
  "contextSummaryRef",
  "reason",
]);

function asPlainObject(value: unknown, label: string): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    throw new A2AProtocolError("invalid_envelope", `${label} 必须是 JSON 对象`);
  }
  return value as Record<string, unknown>;
}

function assertAllowedKeys(obj: Record<string, unknown>, allowed: ReadonlySet<string>, label: string): void {
  for (const key of Object.keys(obj)) {
    if (!allowed.has(key)) {
      throw new A2AProtocolError("unknown_field", `${label} 包含未定义字段：${key}`, { field: key });
    }
  }
}

function requireSingleLine(value: unknown, field: string, max: number): string {
  if (typeof value !== "string") {
    throw new A2AProtocolError("invalid_envelope", `字段 ${field} 必须为字符串`, { field });
  }
  const trimmed = value.trim();
  if (!trimmed || Array.from(trimmed).length > max || hasControlChars(trimmed, false)) {
    throw new A2AProtocolError("invalid_envelope", `字段 ${field} 长度或字符无效`, { field });
  }
  return trimmed;
}

function optionalSingleLine(value: unknown, field: string, max: number): string | undefined {
  if (value === undefined || value === null) return undefined;
  return requireSingleLine(value, field, max);
}

function requireMultiline(value: unknown, field: string, max: number): string {
  if (typeof value !== "string") {
    throw new A2AProtocolError("invalid_envelope", `字段 ${field} 必须为字符串`, { field });
  }
  const trimmed = value.trim();
  if (!trimmed || Array.from(trimmed).length > max || hasControlChars(trimmed, true)) {
    throw new A2AProtocolError("invalid_envelope", `字段 ${field} 长度或字符无效`, { field });
  }
  return trimmed;
}

function optionalMultiline(value: unknown, field: string, max: number): string | undefined {
  if (value === undefined || value === null) return undefined;
  return requireMultiline(value, field, max);
}

function requireSafeInt(value: unknown, field: string, min: number, max = Number.MAX_SAFE_INTEGER): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < min || value > max) {
    throw new A2AProtocolError("invalid_envelope", `字段 ${field} 必须为 ${min}..${max} 的安全整数`, { field });
  }
  return value;
}

function parseEnum<T extends string>(value: unknown, allowed: readonly T[], field: string): T {
  if (typeof value !== "string" || !(allowed as readonly string[]).includes(value)) {
    throw new A2AProtocolError("invalid_envelope", `字段 ${field} 枚举值无效`, { field, value });
  }
  return value as T;
}

function parseProtocolVersion(value: unknown): number {
  if (value !== A2A_PROTOCOL_VERSION) {
    throw new A2AProtocolError("unsupported_version", `不支持的 A2A 协议版本：${String(value)}`, {
      protocolVersion: value,
    });
  }
  return A2A_PROTOCOL_VERSION;
}

function hasPathDotSegment(rawPath: string): boolean {
  const value = rawPath.trim();
  const segments = WINDOWS_PATH_RE.test(value) ? value.split(/[\\/]/) : value.split("/");
  return segments.some((segment) => segment === "." || segment === "..");
}

function optionalSafePath(value: unknown, field: string): string | undefined {
  if (value === undefined || value === null) return undefined;
  const path = requireSingleLine(value, field, A2A_LIMITS.path);
  if (hasPathDotSegment(path)) {
    throw new A2AProtocolError("invalid_path", `路径 ${field} 不能包含 . 或 .. 段`, { field });
  }
  return path;
}

export function normalizeCapabilities(value: unknown, field = "capabilities", required = false): string[] | undefined {
  if (value === undefined) {
    if (required) throw new A2AProtocolError("invalid_envelope", `缺少 ${field}`, { field });
    return undefined;
  }
  if (!Array.isArray(value) || value.length > A2A_LIMITS.capabilitiesMax) {
    throw new A2AProtocolError("invalid_envelope", `字段 ${field} 必须为最多 ${A2A_LIMITS.capabilitiesMax} 项的数组`, {
      field,
    });
  }
  const seen = new Set<string>();
  const out: string[] = [];
  for (const item of value) {
    const token = requireSingleLine(item, field, A2A_LIMITS.capability).toLowerCase();
    if (!CAPABILITY_RE.test(token)) {
      throw new A2AProtocolError("invalid_envelope", `能力标识格式无效：${token}`, { field, token });
    }
    if (!seen.has(token)) {
      seen.add(token);
      out.push(token);
    }
  }
  return out;
}

function parseCompletionCriteria(value: unknown): string[] {
  if (!Array.isArray(value) || value.length > A2A_LIMITS.criteriaMax) {
    throw new A2AProtocolError(
      "invalid_envelope",
      `completionCriteria 必须为最多 ${A2A_LIMITS.criteriaMax} 条的数组`,
      { field: "completionCriteria" },
    );
  }
  return value.map((item, idx) => requireMultiline(item, `completionCriteria[${idx}]`, A2A_LIMITS.criterion));
}

export function parseA2AAgentRef(value: unknown, label = "agent"): A2AAgentRef {
  const obj = asPlainObject(value, label);
  assertAllowedKeys(obj, AGENT_REF_KEYS, label);
  const kind = parseEnum(obj.kind, A2A_AGENT_KINDS, `${label}.kind`);
  const id = requireSingleLine(obj.id, `${label}.id`, A2A_LIMITS.actorId);
  const role = requireSingleLine(obj.role, `${label}.role`, A2A_LIMITS.role);
  const refLabel = optionalSingleLine(obj.label, `${label}.label`, A2A_LIMITS.label);
  let engine: CliEngine | undefined;
  if (obj.engine !== undefined && obj.engine !== null) {
    if (!isCliEngine(obj.engine)) {
      throw new A2AProtocolError("invalid_envelope", `${label}.engine 无效`, { field: `${label}.engine` });
    }
    engine = obj.engine;
  }
  const capabilities = normalizeCapabilities(obj.capabilities, `${label}.capabilities`);
  const deviceId = optionalSingleLine(obj.deviceId, `${label}.deviceId`, A2A_LIMITS.id);
  const sessionKey = optionalSingleLine(obj.sessionKey, `${label}.sessionKey`, A2A_LIMITS.sessionKey);
  return {
    kind,
    id,
    role,
    ...(refLabel !== undefined ? { label: refLabel } : {}),
    ...(engine !== undefined ? { engine } : {}),
    ...(capabilities !== undefined ? { capabilities } : {}),
    ...(deviceId !== undefined ? { deviceId } : {}),
    ...(sessionKey !== undefined ? { sessionKey } : {}),
  };
}

export function parseA2APermissionScope(value: unknown, label = "permissions"): A2APermissionScope {
  const obj = asPlainObject(value, label);
  assertAllowedKeys(obj, PERMISSION_KEYS, label);
  const mode = parseEnum(obj.mode, A2A_PERMISSION_MODES, `${label}.mode`);
  const capabilities = normalizeCapabilities(obj.capabilities, `${label}.capabilities`);
  let allowedTools: string[] | undefined;
  if (obj.allowedTools !== undefined && obj.allowedTools !== null) {
    if (!Array.isArray(obj.allowedTools) || obj.allowedTools.length > A2A_LIMITS.allowedToolsMax) {
      throw new A2AProtocolError("invalid_envelope", `${label}.allowedTools 无效`, { field: `${label}.allowedTools` });
    }
    allowedTools = [...new Set(obj.allowedTools.map((tool, i) => requireSingleLine(tool, `${label}.allowedTools[${i}]`, 128)))];
  }
  let allowHandoff: boolean | undefined;
  if (obj.allowHandoff !== undefined && obj.allowHandoff !== null) {
    if (typeof obj.allowHandoff !== "boolean") {
      throw new A2AProtocolError("invalid_envelope", `${label}.allowHandoff 必须为布尔值`, {
        field: `${label}.allowHandoff`,
      });
    }
    allowHandoff = obj.allowHandoff;
  }
  let maxDepth: number | undefined;
  if (obj.maxDepth !== undefined && obj.maxDepth !== null) {
    maxDepth = requireSafeInt(obj.maxDepth, `${label}.maxDepth`, 1, A2A_LIMITS.maxDepth);
  }
  return {
    mode,
    ...(capabilities !== undefined ? { capabilities } : {}),
    ...(allowedTools !== undefined ? { allowedTools } : {}),
    ...(allowHandoff !== undefined ? { allowHandoff } : {}),
    ...(maxDepth !== undefined ? { maxDepth } : {}),
  };
}

export function parseA2AWorkspaceRef(value: unknown, label = "workspaceRef"): A2AWorkspaceRef {
  const obj = asPlainObject(value, label);
  assertAllowedKeys(obj, WORKSPACE_REF_KEYS, label);
  const workspaceId = requireSingleLine(obj.workspaceId, `${label}.workspaceId`, A2A_LIMITS.id);
  const cwd = optionalSafePath(obj.cwd, `${label}.cwd`);
  const deviceId = optionalSingleLine(obj.deviceId, `${label}.deviceId`, A2A_LIMITS.id);
  const repoRoot = optionalSafePath(obj.repoRoot, `${label}.repoRoot`);
  const branch = optionalSingleLine(obj.branch, `${label}.branch`, A2A_LIMITS.refId);
  const baseRef = optionalSingleLine(obj.baseRef, `${label}.baseRef`, A2A_LIMITS.refId);
  const conversationId = optionalSingleLine(obj.conversationId, `${label}.conversationId`, A2A_LIMITS.id);
  return {
    workspaceId,
    ...(cwd !== undefined ? { cwd } : {}),
    ...(deviceId !== undefined ? { deviceId } : {}),
    ...(repoRoot !== undefined ? { repoRoot } : {}),
    ...(branch !== undefined ? { branch } : {}),
    ...(baseRef !== undefined ? { baseRef } : {}),
    ...(conversationId !== undefined ? { conversationId } : {}),
  };
}

export function parseA2AContextSummaryRef(value: unknown, label = "contextSummaryRef"): A2AContextSummaryRef | null {
  if (value === null || value === undefined) return null;
  const obj = asPlainObject(value, label);
  assertAllowedKeys(obj, CONTEXT_REF_KEYS, label);
  const kind = parseEnum(obj.kind, A2A_CONTEXT_KINDS, `${label}.kind`);
  const refId = optionalSingleLine(obj.refId, `${label}.refId`, A2A_LIMITS.refId);
  const summary = optionalMultiline(obj.summary, `${label}.summary`, A2A_LIMITS.summary);
  const digest = optionalSingleLine(obj.digest, `${label}.digest`, A2A_LIMITS.digest);
  let ancestry: string[] | undefined;
  if (obj.ancestry !== undefined && obj.ancestry !== null) {
    if (!Array.isArray(obj.ancestry) || obj.ancestry.length > A2A_LIMITS.ancestryMax) {
      throw new A2AProtocolError("invalid_envelope", `${label}.ancestry 长度超限`, { field: `${label}.ancestry` });
    }
    ancestry = obj.ancestry.map((item, idx) => requireSingleLine(item, `${label}.ancestry[${idx}]`, A2A_LIMITS.actorId));
  }
  return {
    kind,
    ...(refId !== undefined ? { refId } : {}),
    ...(summary !== undefined ? { summary } : {}),
    ...(digest !== undefined ? { digest } : {}),
    ...(ancestry !== undefined ? { ancestry } : {}),
  };
}

export function agentIdentityKey(ref: Pick<A2AAgentRef, "kind" | "id">): string {
  return `${ref.kind}:${ref.id.trim()}`;
}

export function sameAgentRef(a: Pick<A2AAgentRef, "kind" | "id">, b: Pick<A2AAgentRef, "kind" | "id">): boolean {
  return a.kind === b.kind && a.id.trim() === b.id.trim();
}

export interface A2AEnvelopeParseOptions {
  /** Legacy compatibility read-only mapping for historical synthetic rows where sender===receiver. */
  allowSelfParticipant?: boolean;
}

export function parseA2ATaskEnvelope(value: unknown, options: A2AEnvelopeParseOptions = {}): A2ATaskEnvelope {
  const obj = asPlainObject(value, "A2ATaskEnvelope");
  assertAllowedKeys(obj, ENVELOPE_KEYS, "A2ATaskEnvelope");

  const protocolVersion = parseProtocolVersion(obj.protocolVersion);
  const taskId = requireSingleLine(obj.taskId, "taskId", A2A_LIMITS.id);
  const parentTaskId = obj.parentTaskId === null || obj.parentTaskId === undefined
    ? null
    : requireSingleLine(obj.parentTaskId, "parentTaskId", A2A_LIMITS.id);
  const rootTaskId = requireSingleLine(obj.rootTaskId, "rootTaskId", A2A_LIMITS.id);
  if (parentTaskId !== null && parentTaskId === taskId) {
    throw new A2AProtocolError("cycle_detected", "parentTaskId 不能等于 taskId");
  }
  if (parentTaskId === null && rootTaskId !== taskId) {
    throw new A2AProtocolError("invalid_envelope", "根任务的 rootTaskId 必须等于 taskId");
  }

  const assignmentId = optionalSingleLine(obj.assignmentId, "assignmentId", A2A_LIMITS.id);
  const dispatchId = optionalSingleLine(obj.dispatchId, "dispatchId", A2A_LIMITS.id);
  const runId = optionalSingleLine(obj.runId, "runId", A2A_LIMITS.id);
  const sender = parseA2AAgentRef(obj.sender, "sender");
  const receiver = parseA2AAgentRef(obj.receiver, "receiver");
  if (!options.allowSelfParticipant && sender.kind !== "system" && sameAgentRef(sender, receiver)) {
    throw new A2AProtocolError("cycle_detected", "sender 与 receiver 不能是同一个 Agent");
  }

  const role = requireSingleLine(obj.role, "role", A2A_LIMITS.role);
  const goal = requireMultiline(obj.goal, "goal", A2A_LIMITS.goal);
  const completionCriteria = obj.completionCriteria === undefined ? [] : parseCompletionCriteria(obj.completionCriteria);
  const permissions = parseA2APermissionScope(obj.permissions, "permissions");
  const workspaceRef = parseA2AWorkspaceRef(obj.workspaceRef, "workspaceRef");
  const contextSummaryRef = parseA2AContextSummaryRef(obj.contextSummaryRef, "contextSummaryRef");
  const status = parseEnum(obj.status, A2A_TASK_STATUSES, "status");
  const version = requireSafeInt(obj.version, "version", 1);
  const idempotencyKey = requireSingleLine(obj.idempotencyKey, "idempotencyKey", A2A_LIMITS.idempotencyKey);
  const createdAt = requireSafeInt(obj.createdAt, "createdAt", 0);
  const updatedAt = requireSafeInt(obj.updatedAt, "updatedAt", createdAt);

  return {
    protocolVersion,
    taskId,
    parentTaskId,
    rootTaskId,
    ...(assignmentId !== undefined ? { assignmentId } : {}),
    ...(dispatchId !== undefined ? { dispatchId } : {}),
    ...(runId !== undefined ? { runId } : {}),
    sender,
    receiver,
    role,
    goal,
    completionCriteria,
    permissions,
    workspaceRef,
    contextSummaryRef,
    status,
    version,
    idempotencyKey,
    createdAt,
    updatedAt,
  };
}

export function isTerminalA2ATaskStatus(status: A2ATaskStatus): boolean {
  return status === "accepted" || status === "failed" || status === "cancelled";
}

const STATUS_TRANSITIONS: Record<A2ATaskStatus, readonly A2ATaskStatus[]> = {
  created: ["created", "delegated", "in_progress", "blocked", "failed", "cancelled"],
  delegated: ["delegated", "in_progress", "blocked", "delivered", "review_requested", "failed", "cancelled"],
  in_progress: ["in_progress", "delegated", "blocked", "delivered", "review_requested", "accepted", "failed", "cancelled"],
  blocked: ["blocked", "in_progress", "delegated", "delivered", "accepted", "failed", "cancelled"],
  delivered: ["delivered", "review_requested", "accepted", "in_progress", "delegated", "blocked", "failed", "cancelled"],
  review_requested: ["review_requested", "accepted", "in_progress", "delegated", "blocked", "delivered", "failed", "cancelled"],
  accepted: [],
  failed: [],
  cancelled: [],
};

export function canTransitionA2ATaskStatus(from: A2ATaskStatus, to: A2ATaskStatus): boolean {
  return STATUS_TRANSITIONS[from].includes(to);
}

export function isValidEventStatusPair(
  kind: A2ATaskEventKind,
  toStatus: A2ATaskStatus,
  scope?: A2AAcceptScope,
): boolean {
  switch (kind) {
    case "created":
      return toStatus === "created";
    case "delegated":
      return toStatus === "delegated";
    case "accepted":
      if (scope === "intake") return toStatus === "in_progress";
      if (scope === "completion") return toStatus === "accepted";
      return toStatus === "in_progress" || toStatus === "accepted";
    case "progress":
      return toStatus === "in_progress";
    case "blocked":
      return toStatus === "blocked";
    case "delivered":
      return toStatus === "delivered";
    case "review_requested":
      return toStatus === "review_requested";
    case "handed_off":
      return toStatus === "delegated" || toStatus === "in_progress";
    case "failed":
      return toStatus === "failed";
    case "cancelled":
      return toStatus === "cancelled";
  }
}

export function parseA2ATaskEvent(value: unknown, _options: A2AEnvelopeParseOptions = {}): A2ATaskEvent {
  const obj = asPlainObject(value, "A2ATaskEvent");
  assertAllowedKeys(obj, EVENT_KEYS, "A2ATaskEvent");

  const protocolVersion = parseProtocolVersion(obj.protocolVersion);
  const eventId = requireSingleLine(obj.eventId, "eventId", A2A_LIMITS.id);
  const kind = parseEnum(obj.kind, A2A_TASK_EVENT_KINDS, "kind");
  const scope = obj.scope === undefined || obj.scope === null
    ? undefined
    : parseEnum(obj.scope, A2A_ACCEPT_SCOPES, "scope");
  if (scope !== undefined && kind !== "accepted") {
    throw new A2AProtocolError("invalid_envelope", "仅 accepted 事件允许设置 scope");
  }
  const taskId = requireSingleLine(obj.taskId, "taskId", A2A_LIMITS.id);
  const parentTaskId = obj.parentTaskId === null || obj.parentTaskId === undefined
    ? null
    : requireSingleLine(obj.parentTaskId, "parentTaskId", A2A_LIMITS.id);
  const rootTaskId = requireSingleLine(obj.rootTaskId, "rootTaskId", A2A_LIMITS.id);
  if (parentTaskId !== null && parentTaskId === taskId) {
    throw new A2AProtocolError("cycle_detected", "parentTaskId 不能等于 taskId");
  }
  if (parentTaskId === null && rootTaskId !== taskId) {
    throw new A2AProtocolError("invalid_envelope", "根任务的 rootTaskId 必须等于 taskId");
  }

  const assignmentId = optionalSingleLine(obj.assignmentId, "assignmentId", A2A_LIMITS.id);
  const dispatchId = optionalSingleLine(obj.dispatchId, "dispatchId", A2A_LIMITS.id);
  const runId = optionalSingleLine(obj.runId, "runId", A2A_LIMITS.id);
  const sender = parseA2AAgentRef(obj.sender, "sender");
  const receiver = parseA2AAgentRef(obj.receiver, "receiver");
  if (kind === "handed_off" && sameAgentRef(sender, receiver)) {
    throw new A2AProtocolError("cycle_detected", "handoff 不能转交给自己");
  }

  const role = requireSingleLine(obj.role, "role", A2A_LIMITS.role);
  const fromStatus = obj.fromStatus === undefined || obj.fromStatus === null
    ? undefined
    : parseEnum(obj.fromStatus, A2A_TASK_STATUSES, "fromStatus");
  const toStatus = parseEnum(obj.toStatus, A2A_TASK_STATUSES, "toStatus");
  if (!isValidEventStatusPair(kind, toStatus, scope)) {
    throw new A2AProtocolError("invalid_transition", `事件 ${kind} 不能映射到状态 ${toStatus}`, {
      kind,
      toStatus,
      scope,
    });
  }
  if (fromStatus !== undefined && !canTransitionA2ATaskStatus(fromStatus, toStatus)) {
    throw new A2AProtocolError("invalid_transition", `任务状态不能从 ${fromStatus} 迁移到 ${toStatus}`, {
      fromStatus,
      toStatus,
    });
  }

  const version = requireSafeInt(obj.version, "version", 1);
  const expectedVersion = obj.expectedVersion === undefined || obj.expectedVersion === null
    ? undefined
    : requireSafeInt(obj.expectedVersion, "expectedVersion", 1);
  const idempotencyKey = requireSingleLine(obj.idempotencyKey, "idempotencyKey", A2A_LIMITS.idempotencyKey);
  const contextSummaryRef = obj.contextSummaryRef === undefined
    ? undefined
    : parseA2AContextSummaryRef(obj.contextSummaryRef, "contextSummaryRef");
  const summary = optionalMultiline(obj.summary, "summary", A2A_LIMITS.summary);
  const reason = optionalMultiline(obj.reason, "reason", A2A_LIMITS.reason);
  const occurredAt = requireSafeInt(obj.occurredAt, "occurredAt", 0);

  return {
    protocolVersion,
    eventId,
    kind,
    ...(scope !== undefined ? { scope } : {}),
    taskId,
    parentTaskId,
    rootTaskId,
    ...(assignmentId !== undefined ? { assignmentId } : {}),
    ...(dispatchId !== undefined ? { dispatchId } : {}),
    ...(runId !== undefined ? { runId } : {}),
    sender,
    receiver,
    role,
    ...(fromStatus !== undefined ? { fromStatus } : {}),
    toStatus,
    version,
    ...(expectedVersion !== undefined ? { expectedVersion } : {}),
    idempotencyKey,
    ...(contextSummaryRef !== undefined ? { contextSummaryRef } : {}),
    ...(summary !== undefined ? { summary } : {}),
    ...(reason !== undefined ? { reason } : {}),
    occurredAt,
  };
}

export function parseA2ATaskHandoffRequest(value: unknown): A2ATaskHandoffRequest {
  const obj = asPlainObject(value, "A2ATaskHandoffRequest");
  assertAllowedKeys(obj, HANDOFF_REQUEST_KEYS, "A2ATaskHandoffRequest");

  const protocolVersion = obj.protocolVersion === undefined
    ? A2A_PROTOCOL_VERSION
    : parseProtocolVersion(obj.protocolVersion);
  const taskId = requireSingleLine(obj.taskId, "taskId", A2A_LIMITS.id);
  const expectedVersion = requireSafeInt(obj.expectedVersion, "expectedVersion", 1);
  const idempotencyKey = requireSingleLine(obj.idempotencyKey, "idempotencyKey", A2A_LIMITS.idempotencyKey);
  const from = parseA2AAgentRef(obj.from, "from");
  const to = parseA2AAgentRef(obj.to, "to");
  if (sameAgentRef(from, to)) {
    throw new A2AProtocolError("cycle_detected", "任务 handoff 不能转交给当前持有者自己");
  }
  const targetRole = requireSingleLine(obj.targetRole, "targetRole", A2A_LIMITS.role);
  const requiredCapabilities = normalizeCapabilities(obj.requiredCapabilities, "requiredCapabilities", true)!;

  let requiredPermissions: Partial<A2APermissionScope> | undefined;
  if (obj.requiredPermissions !== undefined && obj.requiredPermissions !== null) {
    const rawPerms = asPlainObject(obj.requiredPermissions, "requiredPermissions");
    assertAllowedKeys(rawPerms, PERMISSION_KEYS, "requiredPermissions");
    requiredPermissions = {};
    if (rawPerms.mode !== undefined) {
      requiredPermissions.mode = parseEnum(rawPerms.mode, A2A_PERMISSION_MODES, "requiredPermissions.mode");
    }
    if (rawPerms.capabilities !== undefined) {
      requiredPermissions.capabilities = normalizeCapabilities(rawPerms.capabilities, "requiredPermissions.capabilities");
    }
    if (rawPerms.allowedTools !== undefined) {
      if (!Array.isArray(rawPerms.allowedTools) || rawPerms.allowedTools.length > A2A_LIMITS.allowedToolsMax) {
        throw new A2AProtocolError("invalid_envelope", "requiredPermissions.allowedTools 无效");
      }
      requiredPermissions.allowedTools = [
        ...new Set(rawPerms.allowedTools.map((t, i) => requireSingleLine(t, `requiredPermissions.allowedTools[${i}]`, 128))),
      ];
    }
    if (rawPerms.allowHandoff !== undefined) {
      if (typeof rawPerms.allowHandoff !== "boolean") {
        throw new A2AProtocolError("invalid_envelope", "requiredPermissions.allowHandoff 必须为布尔值");
      }
      requiredPermissions.allowHandoff = rawPerms.allowHandoff;
    }
    if (rawPerms.maxDepth !== undefined) {
      requiredPermissions.maxDepth = requireSafeInt(rawPerms.maxDepth, "requiredPermissions.maxDepth", 1, A2A_LIMITS.maxDepth);
    }
  }

  const goal = optionalMultiline(obj.goal, "goal", A2A_LIMITS.goal);
  const completionCriteria = obj.completionCriteria === undefined ? undefined : parseCompletionCriteria(obj.completionCriteria);
  const contextSummaryRef = obj.contextSummaryRef === undefined
    ? undefined
    : parseA2AContextSummaryRef(obj.contextSummaryRef, "contextSummaryRef");
  const reason = optionalMultiline(obj.reason, "reason", A2A_LIMITS.reason);

  return {
    protocolVersion,
    taskId,
    expectedVersion,
    idempotencyKey,
    from,
    to,
    targetRole,
    requiredCapabilities,
    ...(requiredPermissions !== undefined ? { requiredPermissions } : {}),
    ...(goal !== undefined ? { goal } : {}),
    ...(completionCriteria !== undefined ? { completionCriteria } : {}),
    ...(contextSummaryRef !== undefined ? { contextSummaryRef } : {}),
    ...(reason !== undefined ? { reason } : {}),
  };
}

const MODE_RANK: Record<A2APermissionMode, number> = {
  readonly: 0,
  default: 1,
  scoped: 1,
  full: 2,
};

const WRITE_OR_EXEC_CAPS = new Set(["workspace:write", "workspace:exec", "write", "edit", "exec"]);

export function deriveRoleCapabilities(role: string, mode: A2APermissionMode): string[] {
  const caps = new Set<string>(["workspace:read"]);
  if (mode === "default" || mode === "full") caps.add("workspace:write");
  if (mode === "full") caps.add("workspace:exec");
  const lower = role.trim().toLowerCase();
  if (/把关|主控|lead|orchestrat|coordinator/.test(lower)) {
    caps.add("orchestrate");
    caps.add("handoff");
    caps.add("review");
  }
  if (/审查|评审|复核|review/.test(lower)) {
    caps.add("review");
  }
  if (/实现|执行|worker|implement|execut/.test(lower)) {
    caps.add("execute");
  }
  return [...caps];
}

export function checkA2APermissionCompatibility(params: {
  currentPermissions: A2APermissionScope;
  requiredCapabilities: readonly string[];
  requiredPermissions?: Partial<A2APermissionScope>;
  targetAgent: A2AAgentRef;
  targetRole: string;
  targetPermissions?: A2APermissionScope;
}): void {
  const { currentPermissions, requiredCapabilities, requiredPermissions, targetAgent, targetRole, targetPermissions } = params;

  if (currentPermissions.allowHandoff === false) {
    throw new A2AProtocolError("permission_mismatch", "当前任务权限不允许转派（allowHandoff=false）");
  }

  const effectiveTargetMode = targetPermissions?.mode ?? requiredPermissions?.mode ?? currentPermissions.mode;
  if (MODE_RANK[effectiveTargetMode] > MODE_RANK[currentPermissions.mode]) {
    throw new A2AProtocolError(
      "permission_mismatch",
      `目标权限模式 ${effectiveTargetMode} 高于当前任务权限 ${currentPermissions.mode}`,
    );
  }
  if (requiredPermissions?.mode && MODE_RANK[effectiveTargetMode] < MODE_RANK[requiredPermissions.mode]) {
    throw new A2AProtocolError(
      "permission_mismatch",
      `目标权限模式 ${effectiveTargetMode} 不满足要求的最低权限 ${requiredPermissions.mode}`,
    );
  }
  const normTools = (items: readonly string[]) => items.map((t) => t.trim()).filter(Boolean);
  if (currentPermissions.mode === "scoped" && !currentPermissions.allowedTools) {
    throw new A2AProtocolError(
      "permission_mismatch",
      "scoped 模式下当前任务缺少已授权的 allowedTools",
    );
  }
  if (targetPermissions?.mode === "scoped" && !targetPermissions.allowedTools) {
    throw new A2AProtocolError(
      "permission_mismatch",
      "scoped 模式下目标缺少已授权的 allowedTools",
    );
  }
  if (
    currentPermissions.mode === "scoped"
    && targetPermissions?.mode === "scoped"
    && currentPermissions.allowedTools
    && targetPermissions.allowedTools
  ) {
    const allowed = new Set(normTools(currentPermissions.allowedTools));
    for (const tool of normTools(targetPermissions.allowedTools)) {
      if (!allowed.has(tool)) {
        throw new A2AProtocolError("permission_mismatch", `目标权限包含未授权工具：${tool}`);
      }
    }
  }
  if (requiredPermissions?.allowedTools?.length) {
    const reqTools = normTools(requiredPermissions.allowedTools);
    if (reqTools.length > 0 && currentPermissions.mode !== "full") {
      if (!currentPermissions.allowedTools || currentPermissions.allowedTools.length === 0) {
        throw new A2AProtocolError(
          "permission_mismatch",
          "非 full 模式下当前任务缺少已授权的 allowedTools，无法满足所需工具约束",
        );
      }
      const currentSet = new Set(normTools(currentPermissions.allowedTools));
      for (const tool of reqTools) {
        if (!currentSet.has(tool)) {
          throw new A2AProtocolError("permission_mismatch", `当前任务权限缺少所需工具：${tool}`);
        }
      }
    }
    if (reqTools.length > 0 && effectiveTargetMode !== "full") {
      const granted = targetPermissions !== undefined
        ? targetPermissions.allowedTools
        : currentPermissions.allowedTools;
      if (!granted || granted.length === 0) {
        throw new A2AProtocolError(
          "permission_mismatch",
          "非 full 模式下目标缺少已授权的 allowedTools，无法满足所需工具约束",
        );
      }
      const grantedSet = new Set(normTools(granted));
      for (const tool of reqTools) {
        if (!grantedSet.has(tool)) {
          throw new A2AProtocolError("permission_mismatch", `目标缺少所需工具权限：${tool}`);
        }
      }
    }
  }

  const normTargetRole = targetRole.trim();
  const normAgentRole = targetAgent.role.trim();
  const normCaps = (items: readonly string[]) => items.map((c) => c.trim().toLowerCase()).filter(Boolean);
  const rawTargetCaps = targetAgent.capabilities !== undefined
    ? normCaps(targetAgent.capabilities)
    : targetPermissions?.capabilities !== undefined
      ? normCaps(targetPermissions.capabilities)
      : deriveRoleCapabilities(normAgentRole, effectiveTargetMode);
  const effectiveCaps = new Set(rawTargetCaps);
  const roleSpecificCaps = deriveRoleCapabilities(normTargetRole, effectiveTargetMode)
    .filter((cap) => !cap.startsWith("workspace:"));
  if (normAgentRole !== normTargetRole) {
    const hasExplicitRoleMatch =
      rawTargetCaps.length > 0
      && roleSpecificCaps.length > 0
      && roleSpecificCaps.every((cap) => effectiveCaps.has(cap));
    if (!hasExplicitRoleMatch) {
      throw new A2AProtocolError(
        "permission_mismatch",
        `目标角色 ${normAgentRole} 与要求的 targetRole（${normTargetRole}）不匹配`,
      );
    }
  }
  if (effectiveTargetMode === "readonly") {
    for (const cap of WRITE_OR_EXEC_CAPS) effectiveCaps.delete(cap);
  }

  const allRequired = [
    ...new Set([
      ...normCaps(requiredCapabilities),
      ...normCaps(requiredPermissions?.capabilities ?? []),
    ]),
  ];
  for (const cap of allRequired) {
    if (effectiveTargetMode === "readonly" && WRITE_OR_EXEC_CAPS.has(cap)) {
      throw new A2AProtocolError("permission_mismatch", `只读目标不能满足写/执行能力要求：${cap}`);
    }
    if (!effectiveCaps.has(cap)) {
      throw new A2AProtocolError("permission_mismatch", `目标 Agent 缺少能力：${cap}`, {
        missingCapability: cap,
        targetId: targetAgent.id,
      });
    }
  }
}

export function detectA2ADelegationCycle(params: {
  ancestry?: readonly string[];
  from: Pick<A2AAgentRef, "kind" | "id">;
  to: Pick<A2AAgentRef, "kind" | "id">;
  maxDepth?: number;
}): string[] {
  const { ancestry = [], from, to, maxDepth = A2A_LIMITS.maxDepth } = params;
  const fromId = from.id.trim();
  const toId = to.id.trim();
  if (!fromId || !toId) {
    throw new A2AProtocolError("invalid_envelope", "Agent id 不能为空");
  }
  if (sameAgentRef(from, to)) {
    throw new A2AProtocolError("cycle_detected", "不能将任务转派或委派给自己");
  }
  const normAncestry = ancestry.map((item) => item.trim()).filter(Boolean);
  const fromKey = agentIdentityKey(from);
  const toKey = agentIdentityKey(to);
  if (normAncestry.includes(toKey) || normAncestry.includes(toId)) {
    throw new A2AProtocolError("cycle_detected", `检测到循环委派：${toKey} 已在任务链路中`, {
      target: toKey,
      ancestry: normAncestry,
    });
  }
  const nextAncestry = normAncestry.includes(fromKey) ? [...normAncestry] : [...normAncestry, fromKey];
  if (nextAncestry.length > maxDepth) {
    throw new A2AProtocolError("depth_exceeded", `任务委派深度超过限制（${maxDepth}）`, {
      depth: nextAncestry.length,
      maxDepth,
    });
  }
  return nextAncestry;
}
