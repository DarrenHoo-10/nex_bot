import type { DatabaseSync } from "node:sqlite";
import type { createPersonalApp } from "../index.ts";
import type { CdcSource } from "./types.ts";

export type PersonalApp = Awaited<ReturnType<typeof createPersonalApp>>;

export type DrainBlockerCode =
  | "root_workspace_coupled"
  | "app_closed"
  | "handoff_draining"
  | "db_unreadable"
  | "cdc_not_active"
  | "http_request_in_flight"
  | "ws_upgrade_in_flight"
  | "stream_auth_in_flight"
  | "heartbeat_in_flight"
  | "attachment_archive_in_flight"
  | "reminder_in_flight"
  | "attachment_job_in_flight"
  | "vault_wakeup_in_flight"
  | "runtime_work_in_flight"
  | "memory_execution_in_flight"
  | "connector_oauth_in_flight"
  | "feishu_registration_in_flight"
  | "feishu_oauth_in_flight"
  | "feishu_app_busy"
  | "wecom_binding_in_flight"
  | "device_wake_in_flight"
  | "tasks_in_flight"
  | "task_runs_in_flight"
  | "model_invocations_in_flight"
  | "maintenance_in_flight"
  | "a2a_in_flight"
  | "topic_inputs_pending"
  | "tool_calls_in_flight"
  | "approvals_pending"
  | "device_calls_in_flight"
  | "device_leases_held"
  | "cli_ops_in_flight"
  | "cli_requests_pending"
  | "cli_outbox_in_flight"
  | "cli_supervision_in_flight"
  | "cli_team_in_flight"
  | "bot_cli_dispatch_in_flight"
  | "routines_in_flight"
  | "group_deliveries_in_flight"
  | "external_delegations_in_flight"
  | "feishu_delivery_in_flight"
  | "feishu_inbound_in_flight"
  | "wecom_inbound_in_flight"
  | "wecom_outbound_in_flight"
  | "identity_revocations_pending"
  | "login_transactions_pending"
  | "device_enrollments_pending"
  | "vault_requests_pending"
  | "vault_wakeups_pending"
  | "attachments_pending"
  | "memory_forget_pending"
  | "bot_lifecycle_pending";

const WORKSPACE_KEY_RE = /^[0-9a-f]{64}$/;
const GENERATION_RE = /^[0-9a-f]{32}$/;

const REQUIRED_CORE_TABLES = [
  "tasks",
  "task_runs",
  "model_invocations",
  "tool_calls",
  "approvals",
  "device_calls",
  "login_transactions",
  "device_enrollments",
] as const;

interface CdcMetaSnapshot {
  source: CdcSource;
  workspaceKey: string;
  generation: string;
  head: number;
  floor: number;
  state: string;
}

function readCdcMeta(db: DatabaseSync, expectedSource: CdcSource): CdcMetaSnapshot | null {
  try {
    const alive = db.prepare("SELECT 1 AS ok").get() as { ok?: unknown } | undefined;
    if (alive?.ok !== 1) return null;
    const hasMeta = db
      .prepare("SELECT 1 AS ok FROM sqlite_master WHERE type = 'table' AND name = '__nex_cdc_meta'")
      .get() as { ok?: unknown } | undefined;
    if (hasMeta?.ok !== 1) return null;
    const row = db
      .prepare(
        "SELECT id, version, source, workspace_key, generation, head, floor, state FROM __nex_cdc_meta WHERE id = 1",
      )
      .get() as Record<string, unknown> | undefined;
    if (!row) return null;
    const id = row.id;
    const version = row.version;
    const source = row.source;
    const workspaceKey = row.workspace_key;
    const generation = row.generation;
    const head = row.head;
    const floor = row.floor;
    const state = row.state;
    if (
      id !== 1 ||
      version !== 1 ||
      source !== expectedSource ||
      typeof workspaceKey !== "string" ||
      !WORKSPACE_KEY_RE.test(workspaceKey) ||
      typeof generation !== "string" ||
      !GENERATION_RE.test(generation) ||
      typeof head !== "number" ||
      !Number.isSafeInteger(head) ||
      head < 0 ||
      typeof floor !== "number" ||
      !Number.isSafeInteger(floor) ||
      floor < 0 ||
      floor > head ||
      typeof state !== "string"
    ) {
      return null;
    }
    return { source: expectedSource, workspaceKey, generation, head, floor, state };
  } catch {
    return null;
  }
}

function verifyDualCdcActive(app: PersonalApp): "ok" | "db_unreadable" | "cdc_not_active" {
  let coreReadable = false;
  let runtimeReadable = false;
  try {
    coreReadable = (app.store.db.prepare("SELECT 1 AS ok").get() as { ok?: unknown } | undefined)?.ok === 1;
  } catch {
    coreReadable = false;
  }
  try {
    runtimeReadable = (app.runtime.projection.db.prepare("SELECT 1 AS ok").get() as { ok?: unknown } | undefined)?.ok === 1;
  } catch {
    runtimeReadable = false;
  }
  if (!coreReadable || !runtimeReadable) return "db_unreadable";

  const coreMeta = readCdcMeta(app.store.db, "core");
  const runtimeMeta = readCdcMeta(app.runtime.projection.db, "runtime");
  if (!coreMeta || !runtimeMeta) return "cdc_not_active";
  if (coreMeta.state !== "active" || runtimeMeta.state !== "active") return "cdc_not_active";
  if (coreMeta.workspaceKey !== runtimeMeta.workspaceKey || coreMeta.generation !== runtimeMeta.generation) {
    return "cdc_not_active";
  }
  return "ok";
}

function listTables(db: DatabaseSync): Set<string> | null {
  try {
    const rows = db.prepare("SELECT name FROM sqlite_master WHERE type = 'table'").all() as Array<{ name?: unknown }>;
    const names = new Set<string>();
    for (const row of rows) {
      if (typeof row.name === "string") names.add(row.name);
    }
    return names;
  } catch {
    return null;
  }
}

function listColumns(db: DatabaseSync, tableName: string): Set<string> | null {
  try {
    const rows = db.prepare(`PRAGMA table_info(${tableName})`).all() as Array<{ name?: unknown }>;
    const names = new Set<string>();
    for (const row of rows) {
      if (typeof row.name === "string") names.add(row.name);
    }
    return names;
  } catch {
    return null;
  }
}

function hasAnyRow(db: DatabaseSync, sql: string, ...params: Array<string | number>): boolean | null {
  try {
    return Boolean(db.prepare(sql).get(...params));
  } catch {
    return null;
  }
}

/**
 * Inspects persisted SQLite state for genuinely in-flight work or unsettled/unknown outcomes.
 * Idle connected devices, idle CLI sessions, idle APNs registrations, and historically settled
 * tasks/tool calls/device calls are intentionally NOT treated as blockers.
 */
function inspectStoreBlockers(db: DatabaseSync, nowMs: number): DrainBlockerCode[] {
  const tables = listTables(db);
  if (!tables) return ["db_unreadable"];

  for (const required of REQUIRED_CORE_TABLES) {
    if (!tables.has(required)) return ["db_unreadable"];
  }

  const blockers = new Set<DrainBlockerCode>();
  const check = (table: string, code: DrainBlockerCode, sql: string, ...params: Array<string | number>) => {
    if (!tables.has(table)) return;
    const hit = hasAnyRow(db, sql, ...params);
    if (hit === null) blockers.add("db_unreadable");
    else if (hit) blockers.add(code);
  };

  // Tasks, runs, model invocations, maintenance, A2A delegations, and queued topic inputs.
  check(
    "tasks",
    "tasks_in_flight",
    "SELECT 1 FROM tasks WHERE ended_at IS NULL OR status IN ('queued','running','awaiting_approval','paused','needs_reconciliation','cancelling') LIMIT 1",
  );
  check(
    "task_runs",
    "task_runs_in_flight",
    "SELECT 1 FROM task_runs WHERE ended_at IS NULL OR status IN ('active','waiting') LIMIT 1",
  );
  check(
    "model_invocations",
    "model_invocations_in_flight",
    "SELECT 1 FROM model_invocations WHERE status IN ('prepared','in_flight','unknown') LIMIT 1",
  );
  check(
    "maintenance_runs",
    "maintenance_in_flight",
    "SELECT 1 FROM maintenance_runs WHERE ended_at IS NULL OR status = 'active' LIMIT 1",
  );
  check(
    "a2a_messages",
    "a2a_in_flight",
    "SELECT 1 FROM a2a_messages WHERE finished_at IS NULL OR status IN ('queued','running') LIMIT 1",
  );
  check(
    "agent_topic_inputs",
    "topic_inputs_pending",
    "SELECT 1 FROM agent_topic_inputs WHERE status = 'pending' LIMIT 1",
  );

  // Tool calls, approvals, remote device calls (including unknown receipts), and held device leases.
  check(
    "tool_calls",
    "tool_calls_in_flight",
    "SELECT 1 FROM tool_calls WHERE status IN ('proposed','awaiting_approval','ready','executing','unknown') LIMIT 1",
  );
  check(
    "approvals",
    "approvals_pending",
    "SELECT 1 FROM approvals WHERE status IN ('pending','approved') LIMIT 1",
  );
  check(
    "device_calls",
    "device_calls_in_flight",
    "SELECT 1 FROM device_calls WHERE status IN ('queued','delivered','running','unknown') LIMIT 1",
  );
  check(
    "device_resource_leases",
    "device_leases_held",
    "SELECT 1 FROM device_resource_leases LIMIT 1",
  );

  // Remote CLI ops, pending requests, outbox, supervision, teams, and bot dispatches.
  // Idle cli_agent_sessions are intentionally allowed.
  check(
    "cli_agent_ops",
    "cli_ops_in_flight",
    "SELECT 1 FROM cli_agent_ops WHERE status IN ('sent','unknown') LIMIT 1",
  );
  check(
    "cli_agent_requests",
    "cli_requests_pending",
    "SELECT 1 FROM cli_agent_requests WHERE status = 'pending' AND expires_at > ? LIMIT 1",
    nowMs,
  );
  check(
    "cli_agent_outbox",
    "cli_outbox_in_flight",
    "SELECT 1 FROM cli_agent_outbox WHERE status IN ('pending','claimed','sent','uncertain') LIMIT 1",
  );
  check(
    "cli_agent_supervision_actions",
    "cli_supervision_in_flight",
    "SELECT 1 FROM cli_agent_supervision_actions WHERE status IN ('pending','sent') LIMIT 1",
  );
  check(
    "cli_team_runs",
    "cli_team_in_flight",
    "SELECT 1 FROM cli_team_runs WHERE status IN ('active','paused') LIMIT 1",
  );
  check(
    "cli_team_workers",
    "cli_team_in_flight",
    "SELECT 1 FROM cli_team_workers WHERE status IN ('starting','active') LIMIT 1",
  );
  check(
    "cli_team_tasks",
    "cli_team_in_flight",
    "SELECT 1 FROM cli_team_tasks WHERE status IN ('waiting','ready','running') LIMIT 1",
  );
  check(
    "cli_team_dispatches",
    "cli_team_in_flight",
    "SELECT 1 FROM cli_team_dispatches WHERE status IN ('starting','running','unknown') LIMIT 1",
  );
  check(
    "cli_team_mail",
    "cli_team_in_flight",
    "SELECT 1 FROM cli_team_mail WHERE status IN ('pending','queued') LIMIT 1",
  );
  check(
    "cli_team_call_receipts",
    "cli_team_in_flight",
    "SELECT 1 FROM cli_team_call_receipts WHERE status IN ('in_progress','unknown') LIMIT 1",
  );
  check(
    "bot_cli_dispatches",
    "bot_cli_dispatch_in_flight",
    "SELECT 1 FROM bot_cli_dispatches WHERE status IN ('running','reviewing','needs_user') LIMIT 1",
  );

  // Routine occurrences, group deliveries, and open external bot delegations.
  check(
    "routine_occurrences",
    "routines_in_flight",
    "SELECT 1 FROM routine_occurrences WHERE status IN ('pending','running','retrying') LIMIT 1",
  );
  check(
    "group_deliveries",
    "group_deliveries_in_flight",
    "SELECT 1 FROM group_deliveries WHERE status IN ('queued','running','waiting') LIMIT 1",
  );
  check(
    "external_bot_delegations",
    "external_delegations_in_flight",
    "SELECT 1 FROM external_bot_delegations WHERE closed_at IS NULL LIMIT 1",
  );

  // Feishu and WeCom inbound/outbound delivery and active channel binding/busy states.
  check(
    "feishu_delivery_parts",
    "feishu_delivery_in_flight",
    "SELECT 1 FROM feishu_delivery_parts WHERE state IN ('pending','sending','needs_reconciliation') LIMIT 1",
  );
  if (tables.has("personal_feishu_messages")) {
    const cols = listColumns(db, "personal_feishu_messages");
    if (!cols) blockers.add("db_unreadable");
    else if (cols.has("state")) {
      check(
        "personal_feishu_messages",
        "feishu_inbound_in_flight",
        "SELECT 1 FROM personal_feishu_messages WHERE state IN ('pending','retry') LIMIT 1",
      );
    }
  }
  if (tables.has("personal_feishu_apps")) {
    const cols = listColumns(db, "personal_feishu_apps");
    if (!cols) blockers.add("db_unreadable");
    else {
      const sql = cols.has("profile_status")
        ? "SELECT 1 FROM personal_feishu_apps WHERE connection = 'busy' OR profile_status = 'pending' OR (bind_code IS NOT NULL AND bind_expires_at > ?) LIMIT 1"
        : "SELECT 1 FROM personal_feishu_apps WHERE connection = 'busy' OR (bind_code IS NOT NULL AND bind_expires_at > ?) LIMIT 1";
      check("personal_feishu_apps", "feishu_app_busy", sql, nowMs);
    }
  }
  check(
    "personal_wecom_messages",
    "wecom_inbound_in_flight",
    "SELECT 1 FROM personal_wecom_messages WHERE state = 'processing' LIMIT 1",
  );
  check(
    "personal_wecom_outbound",
    "wecom_outbound_in_flight",
    "SELECT 1 FROM personal_wecom_outbound WHERE state IN ('sending','retry','unknown') LIMIT 1",
  );
  check(
    "personal_wecom_apps",
    "wecom_binding_in_flight",
    "SELECT 1 FROM personal_wecom_apps WHERE bind_code IS NOT NULL AND bind_expires_at > ? LIMIT 1",
    nowMs,
  );

  // Auth revocations, active login/enrollment transactions, vault requests/wakeups, attachments, memory, and bot lifecycle.
  check(
    "identity_revocations",
    "identity_revocations_pending",
    "SELECT 1 FROM identity_revocations LIMIT 1",
  );
  check(
    "login_transactions",
    "login_transactions_pending",
    "SELECT 1 FROM login_transactions WHERE status = 'pending' AND expires_at > ? LIMIT 1",
    nowMs,
  );
  check(
    "device_enrollments",
    "device_enrollments_pending",
    "SELECT 1 FROM device_enrollments WHERE status IN ('pending','approved') AND expires_at > ? LIMIT 1",
    nowMs,
  );
  check(
    "vault_requests",
    "vault_requests_pending",
    "SELECT 1 FROM vault_requests WHERE status = 'pending' LIMIT 1",
  );
  check(
    "vault_wakeups",
    "vault_wakeups_pending",
    "SELECT 1 FROM vault_wakeups WHERE status = 'pending' LIMIT 1",
  );
  check(
    "pending_attachment_deletions",
    "attachments_pending",
    "SELECT 1 FROM pending_attachment_deletions LIMIT 1",
  );
  check(
    "pending_attachment_uploads",
    "attachments_pending",
    "SELECT 1 FROM pending_attachment_uploads LIMIT 1",
  );
  // Historical 'unknown'/'failed'/'succeeded' assistant_usage rows are settled records; only 'running' is active.
  check(
    "assistant_usage",
    "memory_execution_in_flight",
    "SELECT 1 FROM assistant_usage WHERE status = 'running' LIMIT 1",
  );
  check(
    "memory_forget_rules",
    "memory_forget_pending",
    "SELECT 1 FROM memory_forget_rules WHERE status != 'completed' OR completed_at IS NULL LIMIT 1",
  );
  if (tables.has("bot_lifecycle_operations")) {
    const cols = listColumns(db, "bot_lifecycle_operations");
    if (!cols) blockers.add("db_unreadable");
    else if (cols.has("phase")) {
      check(
        "bot_lifecycle_operations",
        "bot_lifecycle_pending",
        "SELECT 1 FROM bot_lifecycle_operations WHERE phase != 'done' LIMIT 1",
      );
    }
  }
  check(
    "bot_lifecycle_objects",
    "bot_lifecycle_pending",
    "SELECT 1 FROM bot_lifecycle_objects LIMIT 1",
  );
  check(
    "bot_lifecycle_banks",
    "bot_lifecycle_pending",
    "SELECT 1 FROM bot_lifecycle_banks LIMIT 1",
  );

  return [...blockers];
}

/**
 * Pure read-only inspection of why an app cannot currently be drained for handoff.
 * Returns low-sensitivity category codes without exposing paths, SQL, PKs, secrets, or user content.
 */
export function inspectDrainBlockers(app: PersonalApp, isRoot: boolean): DrainBlockerCode[] {
  // The root workspace (`primary`) owns the shared HTTP/WS listener, shared identity entrypoints,
  // `deleted_subjects` tombstones, `FeishuWorkspaceRouter` persistent state, shared dictation provider,
  // and finance routing for all other workspaces. Stopping it independently would disrupt other accounts.
  if (isRoot) return ["root_workspace_coupled"];
  if (!app || !app.handoff || app.handoff.isClosed()) return ["app_closed"];
  if (app.handoff.isDraining()) return ["handoff_draining"];

  const blockers = new Set<DrainBlockerCode>();
  const cdcStatus = verifyDualCdcActive(app);
  if (cdcStatus === "db_unreadable") return ["db_unreadable"];
  if (cdcStatus !== "ok") blockers.add(cdcStatus);

  try {
    for (const code of app.handoff.inspectInFlight()) {
      blockers.add(code);
    }
  } catch {
    blockers.add("db_unreadable");
  }

  for (const code of inspectStoreBlockers(app.store.db, Date.now())) {
    blockers.add(code);
  }

  return [...blockers];
}

/**
 * Drains a single non-root workspace app for migration handoff after admission has already been blocked.
 *
 * Guarantees:
 * - Never drains or stops the coupled root workspace (`isRoot === true`).
 * - Never cancels, aborts, or terminates active/unknown work; returns `false` with zero side effects when busy.
 * - Does not treat idle connected devices, idle CLI sessions, idle APNs registrations, or historically settled
 *   tasks as in-flight work.
 * - Stops all business execution entrypoints and background loops of the selected app only after verifying
 *   zero in-flight/unknown work, while keeping `app.store.db` and `app.runtime.projection.db` open, readable,
 *   and with CDC metadata still `active` so the fence layer can sign the final watermark.
 * - Coordinates with `app.close()` to prevent double-close and never stops the Node process, shared listener,
 *   or other workspaces.
 */
export async function drainForHandoff(app: PersonalApp, isRoot: boolean): Promise<boolean> {
  if (isRoot) return false;
  if (!app || !app.handoff || app.handoff.isClosed()) return false;

  if (app.handoff.isDrained()) {
    return verifyDualCdcActive(app) === "ok" && inspectStoreBlockers(app.store.db, Date.now()).length === 0;
  }

  if (inspectDrainBlockers(app, false).length > 0) return false;

  let stopped = false;
  try {
    stopped = await app.handoff.beginStopBackground(() => {
      return verifyDualCdcActive(app) === "ok" && inspectStoreBlockers(app.store.db, Date.now()).length === 0;
    });
  } catch {
    return false;
  }

  if (!stopped) return false;
  if (app.handoff.isClosed() || !app.handoff.isDrained()) return false;
  if (verifyDualCdcActive(app) !== "ok") return false;
  if (inspectStoreBlockers(app.store.db, Date.now()).length > 0) return false;
  return true;
}
