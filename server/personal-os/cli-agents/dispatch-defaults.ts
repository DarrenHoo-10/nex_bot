// Persistent global fallback and per-Bot overrides for Bot-initiated `cli.start` dispatches.
import { CLI_LIMITS, isCliEffort, isCliEngine, isCliModel, type CliEngine } from "../../../shared/cli-agents.ts";
import {
  emptyDispatchConfig,
  emptyDispatchDefaults,
  isDispatchConfigEmpty,
  isDispatchTargetEmpty,
  parseDispatchDefaults,
  validateDispatchTeam,
  type CliDispatchConfig,
  type CliDispatchDefaults,
  type CliDispatchTarget,
} from "../../../shared/cli-dispatch.ts";
import { now, type CoreStore } from "../store.ts";

function validateTarget(input: unknown, requireEngine: boolean): CliDispatchTarget {
  if (!input || typeof input !== "object" || Array.isArray(input)) {
    throw new Error("配置格式无效");
  }
  const raw = input as Record<string, unknown>;
  let deviceId: string | null = null;
  if (raw.deviceId !== undefined && raw.deviceId !== null && raw.deviceId !== "") {
    if (typeof raw.deviceId !== "string") throw new Error("设备 ID 无效");
    const trimmed = raw.deviceId.trim();
    if (trimmed.length > CLI_LIMITS.deviceId) throw new Error("设备 ID 无效");
    deviceId = trimmed || null;
  }

  let engine: CliEngine | null = null;
  if (raw.engine === null || raw.engine === undefined || raw.engine === "") {
    if (requireEngine) throw new Error("请选择 Harness");
    return { deviceId, engine: null, model: "", effort: "" };
  }
  if (!isCliEngine(raw.engine)) throw new Error("不支持的 Harness");
  engine = raw.engine;

  const modelRaw = raw.model === undefined || raw.model === null ? "" : raw.model;
  if (typeof modelRaw !== "string") throw new Error("模型名称无效");
  const model = modelRaw.trim();
  if (model && !isCliModel(model)) throw new Error("模型名称格式无效");

  const effortRaw = raw.effort === undefined || raw.effort === null ? "" : raw.effort;
  if (typeof effortRaw !== "string") throw new Error("思考强度无效");
  const effort = effortRaw.trim();
  if (effort && !isCliEffort(engine, effort)) throw new Error("思考强度不受当前 Harness 支持");

  return { deviceId, engine, model, effort };
}

function validateConfig(input: unknown, previous: CliDispatchConfig = emptyDispatchConfig(), perBot = false): CliDispatchConfig {
  // A legacy client also sends null to remove a target override. Only team: [] removes a roster.
  if (input === null) return { ...emptyDispatchConfig(), ...(previous.team?.length ? { team: previous.team } : {}) };
  if (!input || typeof input !== "object" || Array.isArray(input)) {
    throw new Error("配置格式无效");
  }
  const raw = input as Record<string, unknown>;
  const team = "team" in raw ? validateDispatchTeam(raw.team) : previous.team;
  if ("team" in raw && !["primary", "fallback", "deviceId", "engine", "model", "effort"].some(key => key in raw)) {
    return { ...previous, team };
  }
  const primary = validateTarget("primary" in raw ? raw.primary : raw, false);
  const fallback = raw.fallback === undefined || raw.fallback === null
    ? null
    : validateTarget(raw.fallback, true);
  const rosterOnly = ("team" in raw || team?.length) && isDispatchTargetEmpty(primary) && !fallback;
  if (perBot && !primary.engine && !rosterOnly) {
    throw new Error("请选择 Harness");
  }
  return { primary, fallback, ...(team && { team }) };
}

export class CliDispatchDefaultsStore {
  constructor(private readonly store: CoreStore) {}

  get(): CliDispatchDefaults {
    const row = this.store.get("SELECT settings_json FROM cli_dispatch_defaults WHERE id=1");
    if (!row) return emptyDispatchDefaults();
    try {
      return parseDispatchDefaults(JSON.parse(String(row.settings_json)));
    } catch {
      return emptyDispatchDefaults();
    }
  }

  private write(next: CliDispatchDefaults): CliDispatchDefaults {
    this.store.run(
      `INSERT INTO cli_dispatch_defaults(id, settings_json, updated_at) VALUES(1, ?, ?)
       ON CONFLICT(id) DO UPDATE SET settings_json=excluded.settings_json, updated_at=excluded.updated_at`,
      JSON.stringify(next),
      now(),
    );
    return next;
  }

  saveGlobal(input: unknown): CliDispatchDefaults {
    const current = this.get();
    const global = validateConfig(input, current.global);
    return this.write({ global, bots: current.bots });
  }

  saveBot(botId: string, input: unknown): CliDispatchDefaults {
    const cleanId = botId.trim();
    if (!cleanId || cleanId.length > 128) throw new Error("Bot ID 无效");
    const current = this.get();
    const bots = { ...current.bots };
    const exists = input === null || this.store.get(
      "SELECT id FROM bots WHERE id=? AND workspace_id=? AND owner_user_id=? AND status!='deleted'",
      cleanId,
      this.store.workspace,
      this.store.owner,
    );
    if (!exists) throw new Error("目标 Bot 不存在");
    const config = validateConfig(input, bots[cleanId], true);
    if (isDispatchConfigEmpty(config)) delete bots[cleanId];
    else bots[cleanId] = config;
    return this.write({ global: current.global, bots });
  }
}
