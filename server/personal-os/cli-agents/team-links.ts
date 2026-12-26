import type { CliDispatchLink } from "../../../shared/cli-agents.ts";
import type { CoreStore } from "../store.ts";

/** For legacy overlap queries only. An explicit claim always wins over a time guess. */
export const UNCLAIMED_TEAM_RUN = `NOT EXISTS (
  SELECT 1 FROM bot_cli_dispatches linked, json_each(linked.team_runs_json) j
  WHERE linked.session_key=r.lead_key AND json_extract(j.value,'$.id')=r.id
)`;

/** Reverse the explicit migration-105 link, including after a rework or session reuse.
 * Legacy time overlap is a fallback for old records, never a dispatch identity. */
export function teamDispatchLink(store: CoreStore, runId: string): CliDispatchLink {
  const rows = store.all(
    `SELECT d.id FROM cli_team_runs r
     JOIN bot_cli_dispatches d ON d.session_key=r.lead_key
     JOIN bots b ON b.id=d.bot_id
     WHERE r.id=? AND b.workspace_id=? AND b.owner_user_id=?
       AND EXISTS (SELECT 1 FROM json_each(d.team_runs_json) j WHERE json_extract(j.value,'$.id')=r.id)
     LIMIT 2`,
    runId, store.workspace, store.owner,
  );
  return rows.length === 1 ? { dispatchId: String(rows[0]!.id) } : {};
}

export interface OpenTeamDispatchRow {
  id: string;
  session_key: string;
  team_runs_json: string | null;
}

/** Open Bot dispatch linked to `runId`, so ending a collaboration from Agent mode cancels it too. */
export function openDispatchForTeamRun(store: CoreStore, runId: string): OpenTeamDispatchRow | undefined {
  const row = store.get(
    `SELECT d.id, d.session_key, d.team_runs_json
     FROM cli_team_runs r
     JOIN bot_cli_dispatches d ON d.session_key=r.lead_key
     JOIN bots b ON b.id=d.bot_id
     WHERE r.id=? AND b.workspace_id=? AND b.owner_user_id=?
       AND d.status IN ('running','reviewing','needs_user')
       AND (
         (d.team_runs_json IS NOT NULL AND EXISTS (SELECT 1 FROM json_each(d.team_runs_json) j WHERE json_extract(j.value,'$.id')=r.id))
         OR (d.team_runs_json IS NULL AND r.status IN ('active','paused') AND ${UNCLAIMED_TEAM_RUN})
       )
     ORDER BY d.updated_at DESC, d.rowid DESC
     LIMIT 1`,
    runId, store.workspace, store.owner,
  );
  if (!row) return undefined;
  return {
    id: String(row.id),
    session_key: String(row.session_key),
    team_runs_json: row.team_runs_json == null ? null : String(row.team_runs_json),
  };
}
