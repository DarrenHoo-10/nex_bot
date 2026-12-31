//! Old workers can have several assignments on one native thread. Every
//! assignment must be closed. Never follow a workbench alias or a child.
use super::*;

pub struct WorkerHistory {
    pub socket: Uuid,
    pub board: String,
    pub version: i64,
    pub item: V,
}

// Use the same predicate for preview and the fresh read under the write
// locks. Only return public display fields in item, never a launch or proof.
const HISTORY: &str = "
SELECT l.socket,b.id,b.version,
       jsonb_build_object('key',s.key,'engine',s.engine,'lastActivityAt',s.last_activity_at,
                          'title',coalesce(nullif(b.title,''),s.title))
FROM app.cli_agent_sessions s
JOIN app.cli_links l ON (l.wid,l.device_id)=(s.wid,s.device_id)
JOIN app.devices d ON (d.wid,d.id,d.connection)=(s.wid,s.device_id,l.socket) AND d.status='bound'
JOIN app.cli_agent_workbench b ON (b.wid,b.session_key,b.device_id,b.engine)=(s.wid,s.key,s.device_id,s.engine)
JOIN app.cli_agent_workbench parent ON (parent.wid,parent.id)=(b.wid,b.parent_id)
JOIN LATERAL (
    SELECT max(r.finished_at) AS closed_at
    FROM app.cli_team_workers w
    JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
    WHERE (w.wid,w.session_key)=(s.wid,s.key)
    HAVING bool_and(
        r.status IN ('finished','cancelled') AND r.finished_at IS NOT NULL
        AND r.lead_key<>s.key AND w.status<>'starting'
        AND (w.device_id,w.engine,w.cwd)=(s.device_id,s.engine,s.cwd)
        AND (w.workbench_id IS NULL OR w.workbench_id=b.id)
        AND (parent.session_key IS NOT DISTINCT FROM r.lead_key OR EXISTS (
            SELECT FROM app.cli_agent_workbench_segments g
            WHERE (g.wid,g.workbench_id,g.session_key)=(parent.wid,parent.id,r.lead_key)))
        -- Older servers kept successful workers active for seven days of
        -- reuse. Do not clean these before their handoff window expires.
        AND NOT (w.status='active' AND r.status='finished' AND r.finished_at>$2
                 AND to_jsonb(w)->>'pool_worker_id' IS NULL)
        AND NOT EXISTS (SELECT FROM app.cli_team_tasks t WHERE (t.wid,t.worker_id)=(w.wid,w.id)
                        AND t.status NOT IN ('succeeded','failed','cancelled'))
        AND NOT EXISTS (SELECT FROM app.cli_team_dispatches a WHERE (a.wid,a.worker_id)=(w.wid,w.id)
                        AND a.status IN ('starting','running','unknown'))
        AND NOT EXISTS (SELECT FROM app.cli_team_reviews g WHERE g.wid=w.wid
                        AND w.id IN (g.implementer,g.reviewer)
                        AND (g.phase NOT IN ('accepted','failed','cancelled')
                             OR g.action IS NOT NULL OR g.pending_phase IS NOT NULL))
        AND NOT EXISTS (SELECT FROM app.cli_team_mail m WHERE (m.wid,m.run_id)=(w.wid,w.run_id)
                        AND m.recipient='worker:'||w.id
                        AND (m.status IN ('pending','queued','held') OR m.hold_reason='uncertain'))
        AND NOT EXISTS (SELECT FROM app.cli_team_effects e WHERE (e.wid,e.worker_id)=(w.wid,w.id))
    )
) history ON s.last_activity_at<=history.closed_at
WHERE s.wid=app.current_wid() AND ($1::text IS NULL OR s.key=$1)
  AND s.key=s.device_id||':'||s.engine||':'||s.native_id AND s.native_id NOT LIKE 'pending-%'
  AND s.last_activity_at>0 AND s.hidden=0 AND s.state='stopped'
  AND s.waiting_for IS NULL AND s.live_in IS NULL AND s.terminal IS NULL
  AND b.kind='worker' AND b.deleted_at IS NULL AND b.pending_handoff_json IS NULL
  AND (b.active_account_id IS NULL OR b.active_account_id=s.account_id)
  AND parent.deleted_at IS NULL AND parent.id<>b.id
  AND NOT EXISTS (SELECT FROM app.cli_agent_workbench other WHERE other.wid=s.wid
                  AND other.id<>b.id AND (other.session_key=s.key OR other.id=s.key))
  AND NOT EXISTS (SELECT FROM app.cli_agent_workbench_segments g WHERE g.wid=s.wid
                  AND ((g.workbench_id=b.id AND g.session_key<>s.key)
                       OR (g.session_key=s.key AND g.workbench_id<>b.id)))
  AND NOT EXISTS (SELECT FROM app.cli_board_changes c WHERE (c.wid,c.workbench_id)=(b.wid,b.id))
  AND NOT EXISTS (SELECT FROM app.cli_team_runs r WHERE (r.wid,r.lead_key)=(s.wid,s.key))
  AND NOT EXISTS (SELECT FROM app.bot_cli_dispatches x WHERE (x.wid,x.session_key)=(s.wid,s.key))
  AND NOT EXISTS (SELECT FROM app.bot_cli_sessions x WHERE (x.wid,x.session_key)=(s.wid,s.key))
  AND NOT EXISTS (SELECT FROM app.group_cli_sessions x WHERE (x.wid,x.session_key)=(s.wid,s.key))
  AND NOT EXISTS (SELECT FROM app.cli_turn_wait x WHERE (x.wid,x.session_key)=(s.wid,s.key))
  AND NOT EXISTS (SELECT FROM app.cli_agent_requests q WHERE (q.wid,q.session_key)=(s.wid,s.key)
                  AND q.status='pending')
  AND NOT EXISTS (SELECT FROM app.vault_requests q WHERE q.wid=s.wid
                  AND q.requester='cli:'||s.key AND q.status='pending')
  AND NOT EXISTS (SELECT FROM app.cli_team_approvals a WHERE (a.wid,a.session_key)=(s.wid,s.key)
                  AND a.state<>'closed')
  AND NOT EXISTS (SELECT FROM app.bot_cli_approvals a WHERE (a.wid,a.session_key)=(s.wid,s.key)
                  AND a.state<>'closed')
  AND NOT EXISTS (SELECT FROM app.cli_agent_supervision_actions a WHERE (a.wid,a.session_key)=(s.wid,s.key)
                  AND a.status IN ('pending','sent'))
  AND NOT EXISTS (SELECT FROM app.cli_tasks t WHERE (t.wid,t.session_key)=(s.wid,s.key)
                  AND t.kind IN ('fork','supervision') AND t.state IN ('pending','running','unknown'))
  AND NOT EXISTS (SELECT FROM app.cli_agent_outbox q WHERE (q.wid,q.workbench_id)=(b.wid,b.id)
                  AND (q.status IN ('pending','claimed','sent','uncertain') OR q.created_at>history.closed_at
                       OR q.status='confirmed' AND NOT EXISTS (
                            SELECT FROM app.cli_agent_ops o WHERE (o.wid,o.id,o.session_key)=(q.wid,q.op_id,s.key)
                            AND (o.created_by='team' OR starts_with(o.created_by,'team:')))))
  AND NOT EXISTS (SELECT FROM app.cli_agent_turns t WHERE (t.wid,t.session_key)=(s.wid,s.key)
                  AND (t.outcome='open' OR t.started_at>history.closed_at))
  -- A human can continue the worker even before its lead formally finishes.
  -- Missing actor attribution must never be treated as proof of team use.
  AND NOT EXISTS (SELECT FROM app.cli_agent_ops o WHERE (o.wid,o.session_key)=(s.wid,s.key)
                  AND (o.group_id IS NOT NULL OR o.status IN ('sent','unknown') OR o.error_code='unknown'
                       OR o.status='succeeded' AND o.op IN ('start','continue','send','steer','compact','regenerate')
                          AND (o.created_at>history.closed_at OR o.created_by='user'
                               OR CASE WHEN pg_input_is_valid(o.args_json, 'jsonb')
                                       THEN o.args_json::jsonb->>'human'='true' ELSE true END
                               OR (o.created_by<>'team' AND NOT starts_with(o.created_by,'team:')))))
";

// The worker-pool migration is present on the release line but not on
// every development database. Check the actual schema before referencing
// it. Failure to read an existing pool must fail the operation.
const EXCLUDE_REUSABLE: &str = "
  AND NOT EXISTS (SELECT FROM app.cli_team_worker_pool p WHERE (p.wid,p.session_key)=(s.wid,s.key)
                  AND (p.state IN ('reserved','bound') OR p.state='available' AND p.expires_at>$3))";

impl<M> PgTx<M> {
    pub async fn team_worker_history(&mut self, key: Option<&str>) -> Result<Vec<WorkerHistory>> {
        let now = self.team_time().await?;
        let has_pool: bool =
            sqlx::query_scalar("SELECT to_regclass('app.cli_team_worker_pool') IS NOT NULL")
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
        let filter = if has_pool { EXCLUDE_REUSABLE } else { "" };
        let sql = format!("{HISTORY}{filter} ORDER BY s.last_activity_at DESC,s.key");
        let mut query = sqlx::query_as(&sql)
            .bind(key)
            .bind(now.saturating_sub(7 * 86_400_000));
        if has_pool {
            query = query.bind(now);
        }
        let rows: Vec<(Uuid, String, i64, V)> =
            query.fetch_all(self.connection()).await.map_err(db_error)?;
        Ok(rows
            .into_iter()
            .map(|(socket, board, version, item)| WorkerHistory {
                socket,
                board,
                version,
                item,
            })
            .collect())
    }
}

impl PgWrite {
    pub async fn team_lock_worker_history(&mut self, key: &str) -> Result<WorkerHistory> {
        // Wait for enqueue/board changes and native activity before taking
        // the qualification snapshot. Never materialize a board from input.
        sqlx::query(
            "SELECT b.id FROM app.cli_agent_workbench b JOIN app.cli_agent_sessions s
             ON (s.wid,s.key)=(b.wid,b.session_key) WHERE b.wid=app.current_wid()
             AND b.session_key=$1 AND b.kind='worker' AND b.deleted_at IS NULL
             FOR UPDATE OF b,s",
        )
        .bind(key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::NotFound)?;
        let mut rows = self.team_worker_history(Some(key)).await?;
        if rows.len() != 1 {
            return Err(CoreError::Conflict);
        }
        rows.pop().ok_or(CoreError::Conflict)
    }
}
