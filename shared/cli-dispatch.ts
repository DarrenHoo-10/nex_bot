import { BOT_TEAM_ROLES_MAX, type BotTeamRole } from "./bot-collaboration.ts";
import { CLI_LIMITS, isCliEffort, isCliEngine, isCliModel, type CliEngine } from "./cli-agents.ts";

// Shared by the broker validator, the device protocol and the task board.
export const DISPATCH_DONE_WHEN_MAX = 6;
export const DISPATCH_DONE_WHEN_ITEM_MAX = 200;

export type CliOpenDispatchStatus = "running" | "needs_user";
export type CliDispatchOutcome = "completed" | "failed" | "cancelled";
export type CliDispatchStatus = CliOpenDispatchStatus | CliDispatchOutcome;
export type CliDispatchWireStatus = CliDispatchStatus | "accepted" | "reviewing";

/** Older Core versions left a returned turn in reviewing, sometimes without the reason. */
export function dispatchOutcome(reason: unknown): CliDispatchOutcome {
  return reason === "error" ? "failed" : reason === "interrupted" ? "cancelled" : "completed";
}

export function parseDispatchStatus(status: unknown, reason?: unknown): CliDispatchStatus | null {
  switch (status) {
    case "running": case "needs_user": case "completed": case "failed": case "cancelled": return status;
    case "accepted": return "completed";
    case "reviewing": return dispatchOutcome(reason);
    default: return null;
  }
}

export function isDispatchOpen(status: CliDispatchWireStatus): status is CliOpenDispatchStatus {
  return status === "running" || status === "needs_user";
}

export interface DispatchCheck {
  item: string;
  /** null means the device could not check this item. Never count a skip as a failed check. */
  ok: boolean | null;
  detail: string;
}

export function isDispatchCheckItem(item: string): boolean {
  if (item === "git:clean" || item === "git:pushed") return true;
  if (!item.startsWith("file:") || item.length > 2 * DISPATCH_DONE_WHEN_ITEM_MAX || Array.from(item).length > DISPATCH_DONE_WHEN_ITEM_MAX) return false;
  const name = item.slice(5);
  return Boolean(name.trim()) && name !== "~" && !/^(?:[\\/]|[A-Za-z]:|~[\\/])|[\p{Cc}\p{Zl}\p{Zp}]/u.test(name)
    && !name.split(/[\\/]/).includes("..");
}

export function parseDispatchChecks(value: unknown): DispatchCheck[] {
  if (!Array.isArray(value)) return [];
  return value.slice(0, DISPATCH_DONE_WHEN_MAX).flatMap((row) => {
    if (!row || typeof row.item !== "string" || !isDispatchCheckItem(row.item)
      || (row.ok !== null && typeof row.ok !== "boolean") || typeof row.detail !== "string") return [];
    return [{ item: row.item, ok: row.ok, detail: row.detail }];
  });
}

export function dispatchCheckLine(check: DispatchCheck): string {
  if (check.ok) return `✓ ${check.item}`;
  return `${check.ok === false ? "✗ " : ""}${check.item} · ${check.detail}`;
}

/** One dispatch target: optional default device, optional Harness, and model/effort. */
export interface CliDispatchTarget {
  deviceId: string | null;
  engine: CliEngine | null;
  model: string;
  effort: string;
}

/** Primary target plus one optional fallback when primary cannot start. */
export interface CliDispatchConfig {
  primary: CliDispatchTarget;
  fallback: CliDispatchTarget | null;
  /** Who does what when work takes several Agents. Empty or absent: the lead decides. */
  team?: BotTeamRole[];
}

/** Workspace-scoped global fallback plus per-Bot overrides (`bots[botId]`). */
export interface CliDispatchDefaults {
  global: CliDispatchConfig;
  bots: Record<string, CliDispatchConfig>;
}

export const EMPTY_DISPATCH_TARGET: CliDispatchTarget = { deviceId: null, engine: null, model: "", effort: "" };

export function emptyDispatchTarget(): CliDispatchTarget {
  return { ...EMPTY_DISPATCH_TARGET };
}

export function emptyDispatchConfig(): CliDispatchConfig {
  return { primary: emptyDispatchTarget(), fallback: null };
}

export function emptyDispatchDefaults(): CliDispatchDefaults {
  return { global: emptyDispatchConfig(), bots: {} };
}

export function isDispatchTargetEmpty(target: CliDispatchTarget | null | undefined): boolean {
  if (!target) return true;
  return !target.deviceId && !target.engine && !target.model && !target.effort;
}

export function isDispatchConfigEmpty(config: CliDispatchConfig | null | undefined): boolean {
  if (!config) return true;
  return !config.team?.length && isDispatchTargetEmpty(config.primary) && isDispatchTargetEmpty(config.fallback);
}

export const SUPPORTED_TEAM_ENGINES: readonly CliEngine[] = ["claude", "codex", "agy", "pi"];

/** Strict on writes and tool calls. Never turn a malformed roster into a partial dispatch. */
export function validateDispatchTeam(value: unknown): BotTeamRole[] {
  if (!Array.isArray(value) || value.length > BOT_TEAM_ROLES_MAX) throw new Error(`team 须为数组，最多 ${BOT_TEAM_ROLES_MAX} 个角色`);
  const names = new Set<string>();
  return Array.from(value, (member: unknown) => {
    if (!member || typeof member !== "object" || Array.isArray(member)) throw new Error("team 角色格式无效");
    const row = member as Record<string, unknown>;
    const role = typeof row.role === "string" ? row.role.trim() : "";
    if (!role || Array.from(role).length > 12 || /[\p{Cc}\p{Zl}\p{Zp}]/u.test(role)) throw new Error("角色名须为 1–12 字的单行文字");
    if (names.has(role)) throw new Error(`角色「${role}」重复`);
    names.add(role);
    const engine = row.engine;
    if (!isCliEngine(engine) || !SUPPORTED_TEAM_ENGINES.includes(engine)) throw new Error(`角色「${role}」不支持该协作引擎`);
    const model = typeof row.model === "string" ? row.model.trim() : row.model ?? "";
    const effort = typeof row.effort === "string" ? row.effort.trim() : row.effort ?? "";
    if (model !== "" && !isCliModel(model)) throw new Error(`角色「${role}」模型名称格式无效`);
    if (effort !== "" && !isCliEffort(engine, effort)) throw new Error(`角色「${role}」的 ${engine} 不支持该思考强度`);
    return { role, engine, model, effort };
  });
}

export function parseDispatchTarget(value: unknown): CliDispatchTarget {
  if (!value || typeof value !== "object") return emptyDispatchTarget();
  const raw = value as Record<string, unknown>;
  const deviceRaw = typeof raw.deviceId === "string" ? raw.deviceId.trim() : "";
  const deviceId = deviceRaw && deviceRaw.length <= CLI_LIMITS.deviceId ? deviceRaw : null;
  if (!isCliEngine(raw.engine)) return { deviceId, engine: null, model: "", effort: "" };
  const engine = raw.engine;
  const model = typeof raw.model === "string" && isCliModel(raw.model.trim()) ? raw.model.trim() : "";
  const effort = typeof raw.effort === "string" && isCliEffort(engine, raw.effort.trim()) ? raw.effort.trim() : "";
  return { deviceId, engine, model, effort };
}

export function parseDispatchConfig(value: unknown): CliDispatchConfig {
  if (!value || typeof value !== "object") return emptyDispatchConfig();
  const raw = value as Record<string, unknown>;
  // Tolerate legacy flat `{ engine, model, effort }` objects.
  const primary = parseDispatchTarget("primary" in raw || "fallback" in raw ? raw.primary : raw);
  const parsedFallback = raw.fallback ? parseDispatchTarget(raw.fallback) : null;
  const fallback = parsedFallback && parsedFallback.engine ? parsedFallback : null;
  const config: CliDispatchConfig = { primary, fallback };
  if (raw.team !== undefined) {
    try { config.team = validateDispatchTeam(raw.team); }
    catch { /* Preserve usable legacy targets when the stored roster is corrupt. */ }
  }
  return config;
}

export function parseDispatchDefaults(value: unknown): CliDispatchDefaults {
  if (!value || typeof value !== "object") return emptyDispatchDefaults();
  const raw = value as Record<string, unknown>;
  const global = parseDispatchConfig(raw.global);
  const bots: Record<string, CliDispatchConfig> = {};
  if (raw.bots && typeof raw.bots === "object" && !Array.isArray(raw.bots)) {
    for (const [botId, entry] of Object.entries(raw.bots as Record<string, unknown>)) {
      if (!botId || botId.length > 128) continue;
      const parsed = parseDispatchConfig(entry);
      if (!isDispatchConfigEmpty(parsed)) bots[botId] = parsed;
    }
  }
  return { global, bots };
}

export interface ResolvedDispatchCandidate extends CliDispatchTarget {
  isFallback: boolean;
}

/** Device and roster overrides are independent. */
export function resolveDispatchConfig(defaults: CliDispatchDefaults, botId: string): CliDispatchConfig {
  const override = defaults.bots[botId];
  const target = override && (!isDispatchTargetEmpty(override.primary) || !isDispatchTargetEmpty(override.fallback))
    ? override : defaults.global;
  const team = override?.team?.length ? override.team : defaults.global.team;
  return { primary: target.primary, fallback: target.fallback, ...(team?.length ? { team } : {}) };
}

/** Returns ordered `cli.start` candidates: `[primary]` or `[primary, fallback]`.
 * Precedence: explicit > Bot override > global fallback.
 * Never carries `model` or `effort` across a different `engine`, and skips
 * `fallback` when the caller explicitly requested a specific `engine`. */
export function resolveDispatchCandidates(
  defaults: CliDispatchDefaults,
  botId: string,
  explicit?: { deviceId?: string; engine?: CliEngine; model?: string; effort?: string },
): ResolvedDispatchCandidate[] {
  const winner = resolveDispatchConfig(defaults, botId);
  const primaryDevice = explicit?.deviceId ?? winner.primary.deviceId;
  const primaryEngine = explicit?.engine ?? winner.primary.engine;
  const sameEngine = primaryEngine !== null && winner.primary.engine === primaryEngine;
  const primary: ResolvedDispatchCandidate = {
    deviceId: primaryDevice,
    engine: primaryEngine,
    model: explicit?.model !== undefined ? explicit.model : (sameEngine ? winner.primary.model : ""),
    effort: explicit?.effort !== undefined ? explicit.effort : (sameEngine ? winner.primary.effort : ""),
    isFallback: false,
  };
  const out: ResolvedDispatchCandidate[] = [primary];
  if (!explicit?.engine && winner.fallback?.engine) {
    out.push({
      deviceId: explicit?.deviceId ?? winner.fallback.deviceId ?? winner.primary.deviceId,
      engine: winner.fallback.engine,
      model: winner.fallback.model,
      effort: winner.fallback.effort,
      isFallback: true,
    });
  }
  return out;
}
