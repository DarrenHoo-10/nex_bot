import type { CliSessionView } from "../../../shared/cli-agents.ts";
import type { CoreStore } from "../store.ts";

// Core knows about historical workers and detached native segments that are
// missing from a phone's (truncated) team tree. Do one lookup per list batch.
export function markMobileRoots(store: CoreStore, sessions: CliSessionView[]) {
  if (!sessions.length) return sessions;
  const excluded = store.all(`WITH candidates(key) AS (SELECT value FROM json_each(?))
    SELECT key FROM candidates c WHERE
      EXISTS (SELECT 1 FROM cli_team_workers t WHERE t.session_key=c.key)
      OR EXISTS (SELECT 1 FROM cli_agent_workbench w WHERE w.session_key=c.key
        AND (w.kind<>'main' OR w.parent_id IS NOT NULL OR w.archived=1 OR w.deleted_at IS NOT NULL))
      OR EXISTS (SELECT 1 FROM cli_agent_workbench_segments s JOIN cli_agent_workbench w ON w.id=s.workbench_id
        WHERE s.session_key=c.key AND w.session_key IS NOT c.key)
      OR EXISTS (SELECT 1 FROM cli_agent_ops o WHERE o.session_key=c.key AND o.op='start' AND o.status='succeeded'
        AND (o.created_by GLOB 'team:*' OR o.created_by GLOB 'bot:*'
          OR CASE WHEN json_valid(o.args_json) THEN json_extract(o.args_json,'$.forkFrom') IS NOT NULL ELSE 0 END))
      OR EXISTS (SELECT 1 FROM bot_cli_dispatches d WHERE d.session_key=c.key
        AND d.status IN ('running','reviewing','needs_user'))`, JSON.stringify(sessions.map(s => s.key)));
  const blocked = new Set(excluded.map(row => String(row.key)));
  for (const s of sessions) {
    s.mobileNotify = !s.hidden && !s.archived && !s.forkOf && !s.sideOf && !blocked.has(s.key);
  }
  return sessions;
}
